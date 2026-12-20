use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime};

use crate::uuid::Uuid;
use anyhow::{Context, Result};
use base64::Engine;
use codey_runtime_core::codex_sqlite::codex_session_db_paths_from_home;
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::codex_config::current_model_provider;
use crate::fs_util::timestamp_millis;
use crate::sqlite_util::table_columns;

const SESSION_BUNDLE_FORMAT: &str = "codey.session";
const SESSION_BUNDLE_VERSION: u32 = 1;
const BINARY_VALUE_KEY: &str = "$codeyBase64";
const SESSION_TRANSFER_DIR: &str = "tmp/codey-session-transfers";
const SESSION_TRANSFER_MAX_BYTES: u64 = 512 * 1024 * 1024;
const SESSION_TRANSFER_TOTAL_MAX_BYTES: u64 = 1024 * 1024 * 1024;
const SESSION_TRANSFER_MAX_ACTIVE_FILES: usize = 16;
const SESSION_TRANSFER_MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);
const SESSION_BUNDLE_METADATA_MAX_BYTES: usize = 1024 * 1024;
const SESSION_ROLLOUT_RECORD_MAX_BYTES: u64 = 64 * 1024 * 1024;
pub const SESSION_TRANSFER_CHUNK_BYTES: usize = 256 * 1024;
static IMPORT_TRANSFER_LOCKS: OnceLock<Mutex<HashMap<Uuid, Weak<Mutex<()>>>>> = OnceLock::new();
static TRANSFER_DIRECTORY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static IMPORT_COMMIT_LOCK: Mutex<()> = Mutex::new(());
static ACTIVE_TRANSFERS: OnceLock<Mutex<HashMap<PathBuf, ActiveTransferState>>> = OnceLock::new();

#[derive(Clone, Copy, Debug)]
struct ActiveTransferState {
    last_activity: SystemTime,
    in_flight_ops: usize,
}

fn active_transfers() -> &'static Mutex<HashMap<PathBuf, ActiveTransferState>> {
    ACTIVE_TRANSFERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_active_transfer(path: &Path) {
    let mut guard = active_transfers()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(
        path.to_path_buf(),
        ActiveTransferState {
            last_activity: SystemTime::now(),
            in_flight_ops: 0,
        },
    );
}

fn unregister_active_transfer(path: &Path) {
    let mut guard = active_transfers()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.remove(path);
}

struct ActiveTransferOpGuard {
    path: PathBuf,
}

impl ActiveTransferOpGuard {
    fn enter(path: &Path) -> Self {
        let mut guard = active_transfers()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard
            .entry(path.to_path_buf())
            .or_insert(ActiveTransferState {
                last_activity: SystemTime::now(),
                in_flight_ops: 0,
            });
        entry.last_activity = SystemTime::now();
        entry.in_flight_ops = entry.in_flight_ops.saturating_add(1);
        Self {
            path: path.to_path_buf(),
        }
    }
}

impl Drop for ActiveTransferOpGuard {
    fn drop(&mut self) {
        let mut guard = active_transfers()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = guard.get_mut(&self.path) {
            entry.in_flight_ops = entry.in_flight_ops.saturating_sub(1);
            entry.last_activity = SystemTime::now();
        }
    }
}

struct LimitedWriter<W> {
    inner: W,
    written: u64,
    max_bytes: u64,
}

impl<W> LimitedWriter<W> {
    fn new(inner: W, max_bytes: u64) -> Self {
        Self {
            inner,
            written: 0,
            max_bytes,
        }
    }

    fn written(&self) -> u64 {
        self.written
    }
}

impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        let requested = u64::try_from(buffer.len()).unwrap_or(u64::MAX);
        if requested > self.max_bytes.saturating_sub(self.written) {
            return Err(std::io::Error::other(format!(
                "会话传输数据超过上限（{} MB）",
                self.max_bytes / 1024 / 1024
            )));
        }
        let written = self.inner.write(buffer)?;
        self.written = self.written.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionBundleMetadata {
    format: String,
    version: u32,
    thread: Map<String, Value>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionImportResult {
    pub status: &'static str,
    pub session_id: String,
    pub title: String,
    pub project_path: String,
    pub duplicated: bool,
    pub message: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExportStartResult {
    pub status: &'static str,
    pub transfer_id: String,
    pub session_id: String,
    pub filename: String,
    pub size: u64,
    pub chunk_size: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionImportStartResult {
    pub status: &'static str,
    pub transfer_id: String,
    pub chunk_size: usize,
    pub max_bytes: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTransferChunkResult {
    pub status: &'static str,
    pub transfer_id: String,
    pub offset: u64,
    pub next_offset: u64,
    pub data: String,
    pub done: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTransferProgress {
    pub status: &'static str,
    pub transfer_id: String,
    pub next_offset: u64,
}

struct SessionExportSource {
    session_id: String,
    filename: String,
    thread: Map<String, Value>,
    rollout_path: PathBuf,
}

pub fn start_export_transfer(home: &Path, session_id: &str) -> Result<SessionExportStartResult> {
    let _directory_guard = transfer_directory_lock();
    let directory = prepare_transfer_directory(home)?;
    let usage = transfer_directory_usage(&directory)?;
    ensure_transfer_capacity(usage, 1, 0)?;
    let source = session_export_source(home, session_id)?;
    rollout_transfer_size(&source.rollout_path)?;

    let transfer_id = Uuid::new_v4().to_string();
    let path = transfer_path(home, TransferKind::Export, &transfer_id)?;
    let result = (|| -> Result<u64> {
        let mut file = create_transfer_file(&path)
            .with_context(|| format!("创建会话导出临时文件失败：{}", path.display()))?;
        let size = {
            let mut writer = LimitedWriter::new(
                std::io::BufWriter::with_capacity(64 * 1024, &mut file),
                SESSION_TRANSFER_MAX_BYTES
                    .min(SESSION_TRANSFER_TOTAL_MAX_BYTES.saturating_sub(usage.bytes)),
            );
            write_session_bundle(&mut writer, &source)?;
            writer
                .flush()
                .with_context(|| format!("刷新会话导出临时文件失败：{}", path.display()))?;
            writer.written()
        };
        Ok(size)
    })();
    let size = match result {
        Ok(size) => size,
        Err(error) => {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
    };

    register_active_transfer(&path);
    Ok(SessionExportStartResult {
        status: "ready",
        transfer_id,
        session_id: source.session_id,
        filename: source.filename,
        size,
        chunk_size: SESSION_TRANSFER_CHUNK_BYTES,
    })
}

pub fn read_export_transfer_chunk(
    home: &Path,
    transfer_id: &str,
    offset: u64,
) -> Result<SessionTransferChunkResult> {
    let path = transfer_path(home, TransferKind::Export, transfer_id)?;
    let _op_guard = ActiveTransferOpGuard::enter(&path);
    let mut file =
        File::open(&path).with_context(|| format!("找不到会话导出传输：{}", path.display()))?;
    let size = file.metadata()?.len();
    if offset > size {
        anyhow::bail!("会话导出分块偏移无效");
    }
    file.seek(SeekFrom::Start(offset))?;
    let remaining = size.saturating_sub(offset);
    let requested = remaining.min(SESSION_TRANSFER_CHUNK_BYTES as u64) as usize;
    let mut bytes = vec![0u8; requested];
    file.read_exact(&mut bytes)?;
    let next_offset = offset.saturating_add(bytes.len() as u64);
    Ok(SessionTransferChunkResult {
        status: "ok",
        transfer_id: transfer_id.to_string(),
        offset,
        next_offset,
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
        done: next_offset >= size,
    })
}

pub fn finish_export_transfer(home: &Path, transfer_id: &str) -> Result<()> {
    let path = transfer_path(home, TransferKind::Export, transfer_id)?;
    unregister_active_transfer(&path);
    remove_transfer_file(home, TransferKind::Export, transfer_id)
}

pub fn start_import_transfer(home: &Path) -> Result<SessionImportStartResult> {
    let _directory_guard = transfer_directory_lock();
    let directory = prepare_transfer_directory(home)?;
    let usage = transfer_directory_usage(&directory)?;
    ensure_transfer_capacity(usage, 1, 0)?;
    let transfer_id = Uuid::new_v4().to_string();
    let path = transfer_path(home, TransferKind::Import, &transfer_id)?;
    create_transfer_file(&path)
        .with_context(|| format!("创建会话导入临时文件失败：{}", path.display()))?;
    register_active_transfer(&path);
    Ok(SessionImportStartResult {
        status: "ready",
        transfer_id,
        chunk_size: SESSION_TRANSFER_CHUNK_BYTES,
        max_bytes: SESSION_TRANSFER_MAX_BYTES
            .min(SESSION_TRANSFER_TOTAL_MAX_BYTES.saturating_sub(usage.bytes)),
    })
}

pub fn append_import_transfer_chunk(
    home: &Path,
    transfer_id: &str,
    offset: u64,
    encoded: &str,
) -> Result<SessionTransferProgress> {
    let max_encoded = SESSION_TRANSFER_CHUNK_BYTES.div_ceil(3) * 4 + 4;
    if encoded.len() > max_encoded {
        anyhow::bail!("会话导入分块超过大小限制");
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .context("会话导入分块不是有效的 Base64")?;
    if bytes.len() > SESSION_TRANSFER_CHUNK_BYTES {
        anyhow::bail!("会话导入分块超过大小限制");
    }
    let next_offset = offset
        .checked_add(bytes.len() as u64)
        .ok_or_else(|| anyhow::anyhow!("会话导入大小溢出"))?;
    if next_offset > SESSION_TRANSFER_MAX_BYTES {
        anyhow::bail!(
            "导入文件超过传输上限（{} MB）",
            SESSION_TRANSFER_MAX_BYTES / 1024 / 1024
        );
    }

    let transfer_lock = import_transfer_lock(transfer_id)?;
    let _transfer_guard = transfer_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _directory_guard = transfer_directory_lock();
    let directory = prepare_transfer_directory(home)?;
    ensure_transfer_capacity(transfer_directory_usage(&directory)?, 0, bytes.len() as u64)?;
    let path = transfer_path(home, TransferKind::Import, transfer_id)?;
    let _op_guard = ActiveTransferOpGuard::enter(&path);
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("找不到会话导入传输：{}", path.display()))?;
    if file.metadata()?.len() != offset {
        anyhow::bail!("会话导入分块顺序不一致，请重新选择文件");
    }
    file.seek(SeekFrom::Start(offset))?;
    file.write_all(&bytes)
        .with_context(|| format!("写入会话导入分块失败：{}", path.display()))?;
    Ok(SessionTransferProgress {
        status: "ok",
        transfer_id: transfer_id.to_string(),
        next_offset,
    })
}

pub fn finish_import_transfer(
    home: &Path,
    project_path: &str,
    transfer_id: &str,
) -> Result<SessionImportResult> {
    let transfer_lock = import_transfer_lock(transfer_id)?;
    let _transfer_guard = transfer_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = transfer_path(home, TransferKind::Import, transfer_id)?;
    let result = {
        let _op_guard = ActiveTransferOpGuard::enter(&path);
        (|| -> Result<SessionImportResult> {
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .with_context(|| format!("找不到会话导入传输：{}", path.display()))?;
            let size = file.metadata()?.len();
            if size == 0 {
                anyhow::bail!("会话导入文件为空");
            }
            if size > SESSION_TRANSFER_MAX_BYTES {
                anyhow::bail!("会话导入文件超过大小限制");
            }
            file.sync_all()
                .with_context(|| format!("保存会话导入临时文件失败：{}", path.display()))?;
            let mut reader = BufReader::with_capacity(64 * 1024, file);
            let bundle = read_session_bundle_metadata(&mut reader)
                .context("数据文件不是有效的 Codey 会话 JSON")?;
            import_session_bundle(home, project_path, bundle, JsonStringReader::new(reader))
        })()
    };
    unregister_active_transfer(&path);
    let _ = fs::remove_file(&path);
    result
}

pub fn abort_import_transfer(home: &Path, transfer_id: &str) -> Result<()> {
    let transfer_lock = import_transfer_lock(transfer_id)?;
    let _transfer_guard = transfer_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = transfer_path(home, TransferKind::Import, transfer_id)?;
    unregister_active_transfer(&path);
    remove_transfer_file(home, TransferKind::Import, transfer_id)
}

fn session_export_source(home: &Path, session_id: &str) -> Result<SessionExportSource> {
    let session_id = normalize_session_id(session_id);
    if session_id.is_empty() {
        anyhow::bail!("无法识别要导出的会话");
    }
    let (thread, _) = find_thread(home, session_id)?
        .ok_or_else(|| anyhow::anyhow!("未找到会话：{session_id}"))?;
    let rollout_path = thread
        .get("rollout_path")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow::anyhow!("会话缺少 rollout 文件路径"))?;
    let rollout_path = if rollout_path.is_absolute() {
        rollout_path
    } else {
        home.join(rollout_path)
    };
    // 压缩或恢复明文时，文件可能先于 SQLite 路径更新。只在原文件缺失时换后缀。
    let rollout_path = if rollout_path.try_exists()? {
        rollout_path
    } else if rollout_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
    {
        rollout_path.with_added_extension("zst")
    } else if is_compressed_rollout(&rollout_path) {
        rollout_path.with_extension("")
    } else {
        rollout_path
    };
    let rollout_path = checked_rollout_path(home, &rollout_path)?;
    let title = thread
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("未命名会话");
    let filename = format!(
        "Codey会话-{}-{}.codey-session.json",
        safe_filename(title),
        short_session_id(session_id)
    );
    Ok(SessionExportSource {
        session_id: session_id.to_string(),
        filename,
        thread,
        rollout_path,
    })
}

fn import_session_bundle<R: BufRead>(
    home: &Path,
    project_path: &str,
    bundle: SessionBundleMetadata,
    rollout: JsonStringReader<R>,
) -> Result<SessionImportResult> {
    let _commit_guard = IMPORT_COMMIT_LOCK
        .lock()
        .map_err(|_| anyhow::anyhow!("会话导入锁已损坏"))?;
    if bundle.format != SESSION_BUNDLE_FORMAT {
        anyhow::bail!("不支持的数据文件：缺少 Codey 会话格式标记");
    }
    if bundle.version != SESSION_BUNDLE_VERSION {
        anyhow::bail!(
            "不支持的会话数据版本：{}（当前支持版本 {}）",
            bundle.version,
            SESSION_BUNDLE_VERSION
        );
    }
    let project_path = if project_path.trim().is_empty() {
        bundle
            .thread
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("数据文件缺少原项目目录，请在项目行使用导入"))?
    } else {
        project_path
    };
    let project = canonical_project_path(project_path)?;
    let provider_id = current_model_provider(home)?;

    let original_id = bundle
        .thread
        .get("id")
        .and_then(Value::as_str)
        .map(normalize_session_id)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("数据文件缺少会话 ID"))?;
    validate_import_session_id(original_id)?;
    let db_path = active_thread_database(home)?
        .ok_or_else(|| anyhow::anyhow!("未找到可写入的 Codex 会话数据库"))?;
    let duplicated = thread_exists(home, original_id)?;
    let session_id = if duplicated {
        Uuid::new_v4().to_string()
    } else {
        original_id.to_string()
    };
    let rollout_path = imported_rollout_path(home, &session_id);
    let title = bundle
        .thread
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("导入的会话")
        .to_string();

    if let Some(parent) = rollout_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("创建导入会话目录失败：{}", parent.display()))?;
    }
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut rollout_file = options
        .open(&rollout_path)
        .with_context(|| format!("创建导入会话文件失败：{}", rollout_path.display()))?;
    let write_result = (|| -> Result<()> {
        {
            let mut writer = std::io::BufWriter::with_capacity(64 * 1024, &mut rollout_file);
            let mut rollout = BufReader::with_capacity(64 * 1024, rollout);
            rewrite_rollout_reader_to(
                &mut writer,
                &mut rollout,
                original_id,
                &session_id,
                &project.to_string_lossy(),
                &provider_id,
            )?;
            rollout
                .into_inner()
                .finish_document()
                .context("会话数据在 rollout 后包含无效内容")?;
            writer
                .flush()
                .with_context(|| format!("写入导入会话文件失败：{}", rollout_path.display()))?;
        }
        rollout_file
            .sync_all()
            .with_context(|| format!("保存导入会话文件失败：{}", rollout_path.display()))
    })();
    drop(rollout_file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&rollout_path);
        return Err(error);
    }

    let insert_result = insert_thread(
        &db_path,
        &bundle.thread,
        &session_id,
        &project.to_string_lossy(),
        &rollout_path.to_string_lossy(),
        &title,
        &provider_id,
    );
    if let Err(error) = insert_result {
        let _ = fs::remove_file(&rollout_path);
        return Err(error);
    }

    let message = if duplicated {
        format!("已导入“{title}”；原会话已存在，已创建副本")
    } else {
        format!("已导入会话“{title}”")
    };
    Ok(SessionImportResult {
        status: "imported",
        session_id,
        title,
        project_path: project.to_string_lossy().to_string(),
        duplicated,
        message,
    })
}

pub(crate) fn find_thread(
    home: &Path,
    session_id: &str,
) -> Result<Option<(Map<String, Value>, PathBuf)>> {
    for db_path in codex_session_db_paths_from_home(home) {
        if !db_path.exists() {
            continue;
        }
        let db = Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        if !has_table(&db, "threads")? {
            continue;
        }
        if let Some(thread) = read_thread_row(&db, session_id)? {
            return Ok(Some((thread, db_path)));
        }
    }
    Ok(None)
}

fn read_thread_row(db: &Connection, session_id: &str) -> Result<Option<Map<String, Value>>> {
    let mut statement = db.prepare("SELECT * FROM threads WHERE id=?1 LIMIT 1")?;
    let columns = statement
        .column_names()
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    let mut rows = statement.query(params![session_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut values = Map::with_capacity(columns.len());
    for (index, column) in columns.into_iter().enumerate() {
        values.insert(column, json_from_sql(row.get_ref(index)?));
    }
    Ok(Some(values))
}

fn json_from_sql(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(value) => Value::from(value),
        ValueRef::Real(value) => serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(value) => Value::String(String::from_utf8_lossy(value).to_string()),
        ValueRef::Blob(value) => json!({
            BINARY_VALUE_KEY: base64::engine::general_purpose::STANDARD.encode(value),
        }),
    }
}

fn sql_from_json(value: &Value) -> Result<SqlValue> {
    match value {
        Value::Null => Ok(SqlValue::Null),
        Value::Bool(value) => Ok(SqlValue::Integer(i64::from(*value))),
        Value::Number(value) => value
            .as_i64()
            .map(SqlValue::Integer)
            .or_else(|| value.as_f64().map(SqlValue::Real))
            .ok_or_else(|| anyhow::anyhow!("会话元数据包含无法写入的数字")),
        Value::String(value) => Ok(SqlValue::Text(value.clone())),
        Value::Object(object) if object.len() == 1 && object.contains_key(BINARY_VALUE_KEY) => {
            let encoded = object
                .get(BINARY_VALUE_KEY)
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("会话元数据包含无效的二进制值"))?;
            Ok(SqlValue::Blob(
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .context("会话元数据包含无效的 Base64 值")?,
            ))
        }
        Value::Array(_) | Value::Object(_) => Ok(SqlValue::Text(value.to_string())),
    }
}

fn active_thread_database(home: &Path) -> Result<Option<PathBuf>> {
    let mut best: Option<(i64, PathBuf)> = None;
    for db_path in codex_session_db_paths_from_home(home) {
        if !db_path.exists() {
            continue;
        }
        let db = Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        if !has_table(&db, "threads")? {
            continue;
        }
        let columns = table_columns(&db, "threads")?;
        if !columns.contains("id") || !columns.contains("rollout_path") || !columns.contains("cwd")
        {
            continue;
        }
        let score_expression = if columns.contains("recency_at_ms") {
            "COALESCE(MAX(recency_at_ms), 0)"
        } else if columns.contains("updated_at_ms") {
            "COALESCE(MAX(updated_at_ms), 0)"
        } else if columns.contains("updated_at") {
            "COALESCE(MAX(updated_at), 0) * 1000"
        } else {
            "COUNT(*)"
        };
        let score = db
            .query_row(
                &format!("SELECT {score_expression} FROM threads"),
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap_or_default();
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score > *best_score)
        {
            best = Some((score, db_path));
        }
    }
    Ok(best.map(|(_, path)| path))
}

fn thread_exists(home: &Path, session_id: &str) -> Result<bool> {
    for db_path in codex_session_db_paths_from_home(home) {
        if !db_path.exists() {
            continue;
        }
        let db = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        if !has_table(&db, "threads")? {
            continue;
        }
        let exists = db
            .query_row(
                "SELECT 1 FROM threads WHERE id=?1 LIMIT 1",
                params![session_id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if exists {
            return Ok(true);
        }
    }
    Ok(false)
}

fn insert_thread(
    db_path: &Path,
    exported: &Map<String, Value>,
    session_id: &str,
    project_path: &str,
    rollout_path: &str,
    title: &str,
    provider_id: &str,
) -> Result<()> {
    let mut db = Connection::open(db_path)
        .with_context(|| format!("打开 Codex 会话数据库失败：{}", db_path.display()))?;
    let target_columns = table_columns(&db, "threads")?;
    let target_set = target_columns
        .iter()
        .map(String::as_str)
        .collect::<std::collections::HashSet<_>>();
    let now_ms = i64::try_from(timestamp_millis()).unwrap_or(i64::MAX);
    let now_seconds = now_ms / 1000;
    let mut overrides = HashMap::<&str, Value>::from([
        ("id", Value::String(session_id.to_string())),
        ("rollout_path", Value::String(rollout_path.to_string())),
        ("cwd", Value::String(project_path.to_string())),
        ("model_provider", Value::String(provider_id.to_string())),
        ("title", Value::String(title.to_string())),
        ("archived", Value::from(0)),
        ("archived_at", Value::Null),
        ("created_at", Value::from(now_seconds)),
        ("created_at_ms", Value::from(now_ms)),
        ("updated_at", Value::from(now_seconds)),
        ("updated_at_ms", Value::from(now_ms)),
        ("recency_at", Value::from(now_seconds)),
        ("recency_at_ms", Value::from(now_ms)),
    ]);
    if target_set.contains("preview")
        && exported
            .get("preview")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
    {
        let preview = exported
            .get("first_user_message")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(title);
        overrides.insert("preview", Value::String(preview.to_string()));
    }

    let mut insert_columns = Vec::new();
    let mut insert_values = Vec::new();
    for column in target_columns {
        let value = overrides
            .get(column.as_str())
            .or_else(|| exported.get(&column));
        let Some(value) = value else {
            continue;
        };
        insert_columns.push(column);
        insert_values.push(sql_from_json(value)?);
    }
    for required in ["id", "rollout_path", "cwd"] {
        if !insert_columns.iter().any(|column| column == required) {
            anyhow::bail!("当前 Codex 会话数据库缺少必要字段：{required}");
        }
    }
    let quoted_columns = insert_columns
        .iter()
        .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(",");
    let placeholders = std::iter::repeat_n("?", insert_values.len())
        .collect::<Vec<_>>()
        .join(",");
    let transaction = db.transaction()?;
    transaction
        .execute(
            &format!("INSERT INTO threads ({quoted_columns}) VALUES ({placeholders})"),
            params_from_iter(insert_values.iter()),
        )
        .context("写入导入会话元数据失败")?;
    transaction.commit()?;
    Ok(())
}

fn is_compressed_rollout(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zst"))
        && path
            .file_stem()
            .and_then(|stem| Path::new(stem).extension())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
}

fn read_rollout_record(reader: &mut impl BufRead, line: &mut String) -> Result<bool> {
    let limit = SESSION_ROLLOUT_RECORD_MAX_BYTES;
    line.clear();
    let read = reader
        .take(limit + 1)
        .read_line(line)
        .context("读取会话 rollout 记录失败")?;
    if read as u64 > limit {
        anyhow::bail!(
            "会话 rollout 单条记录超过安全上限（{} MB）",
            limit / 1024 / 1024
        );
    }
    Ok(read != 0)
}

#[derive(Default)]
struct RolloutSummary {
    identity: crate::session_model::RolloutIdentity,
    last_metadata_id: Option<String>,
    records: usize,
}

impl RolloutSummary {
    // 分支历史可能含已声明的祖先。导入时只改写当前线程的项目和线路。
    fn observe(&mut self, value: &Value, owner: &str) -> Result<bool> {
        self.records += 1;
        if value.get("type").and_then(Value::as_str) != Some("session_meta") {
            return Ok(false);
        }
        let payload = value
            .get("payload")
            .and_then(Value::as_object)
            .context("会话 session_meta 缺少有效 payload")?;
        let id = payload
            .get("id")
            .and_then(Value::as_str)
            .context("会话元数据缺少 ID")?;
        self.identity
            .observe(value, owner)
            .context("会话元数据 ID 与索引不一致")?;
        anyhow::ensure!(
            self.last_metadata_id.as_deref() != Some(id),
            "会话数据包含重复的 session_meta 记录"
        );
        if let Some(thread) = payload.get("thread_id") {
            anyhow::ensure!(thread.as_str() == Some(id), "会话元数据身份字段不一致");
        }
        // Codex 的子代理线程有独立的 id，但 session_id 可以指向父会话。
        if let Some(session) = payload.get("session_id")
            && session.as_str() != Some(id)
        {
            let parent = payload.get("parent_thread_id");
            let spawn_parent =
                value.pointer("/payload/source/subagent/thread_spawn/parent_thread_id");
            anyhow::ensure!(
                session.as_str().is_some_and(|s| !s.trim().is_empty())
                    && parent.or(spawn_parent) == Some(session)
                    && spawn_parent.is_none_or(|p| p == session),
                "会话元数据身份字段不一致"
            );
        }
        self.last_metadata_id = Some(id.to_owned());
        Ok(id == owner)
    }

    fn validate(&self) -> Result<()> {
        anyhow::ensure!(self.records > 0, "会话数据为空");
        anyhow::ensure!(
            self.last_metadata_id.is_some(),
            "会话数据缺少 session_meta 记录"
        );
        Ok(())
    }
}

fn write_session_bundle(
    writer: &mut LimitedWriter<impl Write>,
    source: &SessionExportSource,
) -> Result<()> {
    let rollout_path = &source.rollout_path;
    writer.write_all(b"{\"format\":")?;
    serde_json::to_writer(&mut *writer, SESSION_BUNDLE_FORMAT)?;
    write!(
        writer,
        ",\"version\":{SESSION_BUNDLE_VERSION},\"exportedAtMs\":{},\"thread\":",
        timestamp_millis()
    )?;
    serde_json::to_writer(&mut *writer, &source.thread)?;
    writer.write_all(b",\"rollout\":\"")?;
    anyhow::ensure!(
        writer.written() <= SESSION_BUNDLE_METADATA_MAX_BYTES as u64,
        "会话元数据超过安全上限（{} MB）",
        SESSION_BUNDLE_METADATA_MAX_BYTES / 1024 / 1024
    );

    let file = File::open(rollout_path)
        .with_context(|| format!("读取会话数据失败：{}", rollout_path.display()))?;
    let input: Box<dyn Read> = if is_compressed_rollout(rollout_path) {
        Box::new(zstd::Decoder::new(file).context("打开压缩会话数据失败")?)
    } else {
        Box::new(file)
    };
    let mut reader = BufReader::new(input);
    let mut line = String::new();
    let mut summary = RolloutSummary::default();
    while read_rollout_record(&mut reader, &mut line)? {
        if !line.trim().is_empty() {
            let value: Value =
                serde_json::from_str(&line).context("会话 rollout 包含无效的 JSONL 记录")?;
            summary.observe(&value, &source.session_id)?;
        }
        write_json_string_content(writer, &line)?;
    }
    summary.validate()?;
    writer.write_all(b"\"}")?;
    Ok(())
}

fn write_json_string_content(writer: &mut impl Write, value: &str) -> std::io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let bytes = value.as_bytes();
    let mut chunk_start = 0;
    for (index, byte) in bytes.iter().copied().enumerate() {
        let escaped = match byte {
            b'"' => Some(br#"\""#.as_slice()),
            b'\\' => Some(br#"\\"#.as_slice()),
            b'\x08' => Some(br#"\b"#.as_slice()),
            b'\x0c' => Some(br#"\f"#.as_slice()),
            b'\n' => Some(br#"\n"#.as_slice()),
            b'\r' => Some(br#"\r"#.as_slice()),
            b'\t' => Some(br#"\t"#.as_slice()),
            _ => None,
        };
        if let Some(escaped) = escaped {
            writer.write_all(&bytes[chunk_start..index])?;
            writer.write_all(escaped)?;
            chunk_start = index + 1;
        } else if byte < b' ' {
            writer.write_all(&bytes[chunk_start..index])?;
            writer.write_all(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[(byte >> 4) as usize],
                HEX[(byte & 0x0f) as usize],
            ])?;
            chunk_start = index + 1;
        }
    }
    writer.write_all(&bytes[chunk_start..])
}

fn rollout_transfer_size(rollout_path: &Path) -> Result<u64> {
    let source_bytes = fs::metadata(rollout_path)
        .with_context(|| format!("读取会话数据大小失败：{}", rollout_path.display()))?
        .len();
    if source_bytes > SESSION_TRANSFER_MAX_BYTES {
        anyhow::bail!(
            "会话数据超过导出上限（{} MB）",
            SESSION_TRANSFER_MAX_BYTES / 1024 / 1024
        );
    }
    Ok(source_bytes)
}

#[cfg(test)]
fn rewrite_rollout_to(
    writer: &mut impl Write,
    rollout: &str,
    original_id: &str,
    session_id: &str,
    project_path: &str,
    provider_id: &str,
) -> Result<()> {
    let mut reader = BufReader::new(rollout.as_bytes());
    rewrite_rollout_reader_to(
        writer,
        &mut reader,
        original_id,
        session_id,
        project_path,
        provider_id,
    )
}

fn rewrite_rollout_reader_to(
    writer: &mut impl Write,
    reader: &mut impl BufRead,
    original_id: &str,
    session_id: &str,
    project_path: &str,
    provider_id: &str,
) -> Result<()> {
    let mut summary = RolloutSummary::default();
    let mut line = String::new();
    while read_rollout_record(reader, &mut line)? {
        if line.trim().is_empty() {
            continue;
        }
        let mut value: Value =
            serde_json::from_str(&line).context("会话 rollout 包含无效的 JSONL 记录")?;
        if summary.observe(&value, original_id)? {
            value["payload"]["cwd"] = Value::String(project_path.to_string());
            value["payload"]["model_provider"] = Value::String(provider_id.to_string());
        }
        replace_exact_string(&mut value, original_id, session_id);
        serde_json::to_writer(&mut *writer, &value)?;
        writer.write_all(b"\n")?;
    }
    summary.validate()
}

fn read_session_bundle_metadata<R: BufRead>(reader: &mut R) -> Result<SessionBundleMetadata> {
    let mut prefix = Vec::new();
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut top_level_string_start = None;
    let mut candidate_key = None::<String>;
    let mut awaiting_rollout_string = false;

    loop {
        let mut byte = [0_u8; 1];
        reader
            .read_exact(&mut byte)
            .context("会话数据缺少 rollout 字段")?;
        let byte = byte[0];
        prefix.push(byte);
        if prefix.len() > SESSION_BUNDLE_METADATA_MAX_BYTES {
            anyhow::bail!(
                "会话元数据超过安全上限（{} MB）",
                SESSION_BUNDLE_METADATA_MAX_BYTES / 1024 / 1024
            );
        }

        if awaiting_rollout_string {
            if byte.is_ascii_whitespace() {
                continue;
            }
            if byte != b'"' {
                anyhow::bail!("会话数据的 rollout 字段必须是字符串");
            }
            prefix.pop();
            prefix.extend_from_slice(b"null}");
            return serde_json::from_slice(&prefix).context("会话元数据格式无效");
        }

        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            match byte {
                b'\\' => escaped = true,
                b'"' => {
                    in_string = false;
                    if depth == 1
                        && let Some(start) = top_level_string_start.take()
                    {
                        candidate_key = serde_json::from_slice::<String>(&prefix[start..]).ok();
                    }
                }
                _ => {}
            }
            continue;
        }

        match byte {
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                candidate_key = None;
            }
            b'}' | b']' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| anyhow::anyhow!("会话元数据括号不匹配"))?;
                candidate_key = None;
            }
            b'"' => {
                in_string = true;
                if depth == 1 {
                    top_level_string_start = Some(prefix.len() - 1);
                }
            }
            b':' if depth == 1 => {
                if candidate_key.take().as_deref() == Some("rollout") {
                    awaiting_rollout_string = true;
                }
            }
            byte if byte.is_ascii_whitespace() => {}
            _ => candidate_key = None,
        }
    }
}

struct JsonStringReader<R> {
    inner: R,
    pending: std::collections::VecDeque<u8>,
    finished: bool,
}

impl<R> JsonStringReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            pending: std::collections::VecDeque::new(),
            finished: false,
        }
    }
}

impl<R: Read> JsonStringReader<R> {
    fn read_byte(&mut self) -> std::io::Result<u8> {
        let mut byte = [0_u8; 1];
        self.inner.read_exact(&mut byte)?;
        Ok(byte[0])
    }

    fn read_hex_quad(&mut self) -> std::io::Result<u16> {
        let mut value = 0_u16;
        for _ in 0..4 {
            let digit = self.read_byte()?;
            let digit = match digit {
                b'0'..=b'9' => u16::from(digit - b'0'),
                b'a'..=b'f' => u16::from(digit - b'a' + 10),
                b'A'..=b'F' => u16::from(digit - b'A' + 10),
                _ => return Err(invalid_json_string("rollout 包含无效 Unicode 转义")),
            };
            value = (value << 4) | digit;
        }
        Ok(value)
    }

    fn push_unicode_escape(&mut self) -> std::io::Result<()> {
        let first = self.read_hex_quad()?;
        let scalar = if (0xD800..=0xDBFF).contains(&first) {
            if self.read_byte()? != b'\\' || self.read_byte()? != b'u' {
                return Err(invalid_json_string("rollout 包含不完整 Unicode 代理对"));
            }
            let second = self.read_hex_quad()?;
            if !(0xDC00..=0xDFFF).contains(&second) {
                return Err(invalid_json_string("rollout 包含无效 Unicode 代理对"));
            }
            0x10000 + ((u32::from(first) - 0xD800) << 10) + (u32::from(second) - 0xDC00)
        } else if (0xDC00..=0xDFFF).contains(&first) {
            return Err(invalid_json_string("rollout 包含孤立 Unicode 低代理项"));
        } else {
            u32::from(first)
        };
        let character = char::from_u32(scalar)
            .ok_or_else(|| invalid_json_string("rollout 包含无效 Unicode 标量"))?;
        let mut encoded = [0_u8; 4];
        self.pending
            .extend(character.encode_utf8(&mut encoded).as_bytes());
        Ok(())
    }

    fn finish_document(mut self) -> Result<()> {
        if !self.finished {
            anyhow::bail!("rollout 字符串没有完整结束");
        }
        let mut found_object_end = false;
        let mut byte = [0_u8; 1];
        loop {
            match self.inner.read(&mut byte) {
                Ok(0) => break,
                Ok(_) if byte[0].is_ascii_whitespace() => {}
                Ok(_) if byte[0] == b'}' && !found_object_end => found_object_end = true,
                Ok(_) => anyhow::bail!("rollout 后存在不支持的额外字段或内容"),
                Err(error) => return Err(error).context("读取会话数据结尾失败"),
            }
        }
        if !found_object_end {
            anyhow::bail!("会话数据缺少对象结束符");
        }
        Ok(())
    }
}

impl<R: Read> Read for JsonStringReader<R> {
    fn read(&mut self, output: &mut [u8]) -> std::io::Result<usize> {
        if output.is_empty() || (self.finished && self.pending.is_empty()) {
            return Ok(0);
        }
        let mut written = 0usize;
        while written < output.len() {
            if let Some(byte) = self.pending.pop_front() {
                output[written] = byte;
                written += 1;
                continue;
            }
            if self.finished {
                break;
            }
            let byte = self.read_byte().map_err(|error| {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    invalid_json_string("rollout 字符串没有完整结束")
                } else {
                    error
                }
            })?;
            match byte {
                b'"' => self.finished = true,
                b'\\' => match self.read_byte()? {
                    b'"' => self.pending.push_back(b'"'),
                    b'\\' => self.pending.push_back(b'\\'),
                    b'/' => self.pending.push_back(b'/'),
                    b'b' => self.pending.push_back(0x08),
                    b'f' => self.pending.push_back(0x0c),
                    b'n' => self.pending.push_back(b'\n'),
                    b'r' => self.pending.push_back(b'\r'),
                    b't' => self.pending.push_back(b'\t'),
                    b'u' => self.push_unicode_escape()?,
                    _ => return Err(invalid_json_string("rollout 包含无效转义")),
                },
                0x00..=0x1f => {
                    return Err(invalid_json_string("rollout 包含未转义控制字符"));
                }
                byte => self.pending.push_back(byte),
            }
        }
        Ok(written)
    }
}

fn invalid_json_string(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

fn replace_exact_string(value: &mut Value, old: &str, new: &str) {
    match value {
        Value::String(current) if current == old => *current = new.to_string(),
        Value::Array(items) => {
            for item in items {
                replace_exact_string(item, old, new);
            }
        }
        Value::Object(object) => {
            for child in object.values_mut() {
                replace_exact_string(child, old, new);
            }
        }
        _ => {}
    }
}

fn import_transfer_lock(transfer_id: &str) -> Result<Arc<Mutex<()>>> {
    let transfer_id = Uuid::parse_str(transfer_id.trim()).context("会话传输 ID 无效")?;
    let locks = IMPORT_TRANSFER_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&transfer_id).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(transfer_id, Arc::downgrade(&lock));
    Ok(lock)
}

#[derive(Clone, Copy)]
enum TransferKind {
    Export,
    Import,
}

impl TransferKind {
    fn prefix(self) -> &'static str {
        match self {
            Self::Export => "export",
            Self::Import => "import",
        }
    }
}

fn create_transfer_file(path: &Path) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path)
}

fn prepare_transfer_directory(home: &Path) -> Result<PathBuf> {
    let directory = home.join(SESSION_TRANSFER_DIR);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
        .create(&directory)
        .with_context(|| format!("创建会话传输目录失败：{}", directory.display()))?;
    #[cfg(unix)]
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
        .context("限制会话传输目录权限失败")?;
    let now = SystemTime::now();
    for entry in fs::read_dir(&directory)
        .with_context(|| format!("扫描会话传输目录失败：{}", directory.display()))?
        .filter_map(Result::ok)
    {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= SESSION_TRANSFER_MAX_AGE);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(directory)
}

#[derive(Clone, Copy, Debug, Default)]
struct TransferDirectoryUsage {
    files: usize,
    bytes: u64,
}

fn transfer_directory_lock() -> std::sync::MutexGuard<'static, ()> {
    TRANSFER_DIRECTORY_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn transfer_directory_usage(directory: &Path) -> Result<TransferDirectoryUsage> {
    let mut usage = TransferDirectoryUsage::default();
    for entry in fs::read_dir(directory)
        .with_context(|| format!("扫描会话传输目录失败：{}", directory.display()))?
        .filter_map(Result::ok)
    {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        usage.files = usage.files.saturating_add(1);
        usage.bytes = usage.bytes.saturating_add(metadata.len());
    }
    Ok(usage)
}

fn ensure_transfer_capacity(
    usage: TransferDirectoryUsage,
    additional_files: usize,
    additional_bytes: u64,
) -> Result<()> {
    if usage.files.saturating_add(additional_files) > SESSION_TRANSFER_MAX_ACTIVE_FILES {
        anyhow::bail!(
            "同时进行的会话传输过多（上限 {} 个），请稍后重试",
            SESSION_TRANSFER_MAX_ACTIVE_FILES
        );
    }
    if usage.bytes.saturating_add(additional_bytes) > SESSION_TRANSFER_TOTAL_MAX_BYTES {
        anyhow::bail!(
            "会话传输临时数据超过总上限（{} MB），请完成或取消已有传输",
            SESSION_TRANSFER_TOTAL_MAX_BYTES / 1024 / 1024
        );
    }
    Ok(())
}

fn transfer_path(home: &Path, kind: TransferKind, transfer_id: &str) -> Result<PathBuf> {
    let transfer_id = Uuid::parse_str(transfer_id.trim()).context("会话传输 ID 无效")?;
    Ok(home
        .join(SESSION_TRANSFER_DIR)
        .join(format!("{}-{}.part", kind.prefix(), transfer_id)))
}

fn remove_transfer_file(home: &Path, kind: TransferKind, transfer_id: &str) -> Result<()> {
    let path = transfer_path(home, kind, transfer_id)?;
    crate::fs_util::remove_file_if_exists(&path)
        .with_context(|| format!("清理会话传输临时文件失败：{}", path.display()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionTransferFileStatus {
    CleanableStale {
        kind_label: &'static str,
        fingerprint: crate::fs_util::FileFingerprint,
        size_bytes: u64,
    },
    ProtectedInUse {
        reason: String,
        size_bytes: u64,
    },
    ProtectedUnverified {
        reason: String,
        size_bytes: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SessionTransferScannedEntry {
    pub path: PathBuf,
    pub status: SessionTransferFileStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeleteTransferOutcome {
    Cleaned(u64),
    Skipped(String),
}

fn parse_known_transfer_part_name(file_name: &str) -> Option<(TransferKind, Uuid)> {
    let stem = file_name.strip_suffix(".part")?;
    if let Some(rest) = stem.strip_prefix("export-") {
        Some((TransferKind::Export, Uuid::parse_str(rest).ok()?))
    } else if let Some(rest) = stem.strip_prefix("import-") {
        Some((TransferKind::Import, Uuid::parse_str(rest).ok()?))
    } else {
        None
    }
}

fn transfer_file_lock_contended(path: &Path) -> bool {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(false);
    match options.open(path) {
        Ok(file) => match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(_) => true,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        // 只读或权限受限时不在扫描期误判为锁占用，交由年龄与活动表继续判断；Windows 独占句柄打开会在此报错并视为占用。
        Err(error) => {
            #[cfg(windows)]
            {
                const ERROR_SHARING_VIOLATION: i32 = 32;
                const ERROR_LOCK_VIOLATION: i32 = 33;
                matches!(
                    error.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
                )
            }
            #[cfg(not(windows))]
            {
                let _ = error;
                false
            }
        }
    }
}

fn active_transfer_busy_reason(path: &Path, now: SystemTime) -> Option<&'static str> {
    let guard = active_transfers()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let state = guard.get(path)?;
    if state.in_flight_ops > 0 {
        return Some("会话导入/导出分块读写正在进行中");
    }
    let active_recently = now
        .duration_since(state.last_activity)
        .map_or(true, |age| age < SESSION_TRANSFER_MAX_AGE);
    if active_recently {
        return Some("会话导入/导出任务尚未结束（未满 6 小时保留时限）");
    }
    None
}

/// 纯只读扫描会话传输目录，绝不创建目录或触发 `prepare_transfer_directory` 的自动清理。
pub(crate) fn inspect_transfer_files_readonly(
    home: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
) -> std::io::Result<Vec<SessionTransferScannedEntry>> {
    use std::sync::atomic::Ordering;

    let directory = home.join(SESSION_TRANSFER_DIR);
    match fs::symlink_metadata(&directory) {
        Ok(meta) if crate::fs_util::is_symlink_or_reparse_point(&meta) => {
            return Ok(vec![SessionTransferScannedEntry {
                path: directory,
                status: SessionTransferFileStatus::ProtectedUnverified {
                    reason: "会话传输目录为符号链接，已拒绝跟随".to_string(),
                    size_bytes: 0,
                },
            }]);
        }
        Ok(meta) if !meta.is_dir() => {
            return Ok(vec![SessionTransferScannedEntry {
                path: directory,
                status: SessionTransferFileStatus::ProtectedUnverified {
                    reason: "会话传输路径不是普通目录".to_string(),
                    size_bytes: meta.len(),
                },
            }]);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }

    let now = SystemTime::now();
    let mut results = Vec::new();
    for entry in fs::read_dir(&directory)? {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let entry = entry?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_file() {
            results.push(SessionTransferScannedEntry {
                path,
                status: SessionTransferFileStatus::ProtectedUnverified {
                    reason: "非普通暂存文件或包含链接，保留原状".to_string(),
                    size_bytes: 0,
                },
            });
            continue;
        }
        let file_name = entry.file_name();
        let Some((kind, _uuid)) = file_name.to_str().and_then(parse_known_transfer_part_name)
        else {
            results.push(SessionTransferScannedEntry {
                path,
                status: SessionTransferFileStatus::ProtectedUnverified {
                    reason: "文件名不属于已知会话导入/导出 .part 暂存格式".to_string(),
                    size_bytes: meta.len(),
                },
            });
            continue;
        };
        let kind_label = match kind {
            TransferKind::Export => "会话导出暂存",
            TransferKind::Import => "会话导入暂存",
        };
        if let Some(reason) = active_transfer_busy_reason(&path, now) {
            results.push(SessionTransferScannedEntry {
                path,
                status: SessionTransferFileStatus::ProtectedInUse {
                    reason: reason.to_string(),
                    size_bytes: meta.len(),
                },
            });
            continue;
        }
        if transfer_file_lock_contended(&path) {
            results.push(SessionTransferScannedEntry {
                path,
                status: SessionTransferFileStatus::ProtectedInUse {
                    reason: "暂存文件正被进程持锁占用".to_string(),
                    size_bytes: meta.len(),
                },
            });
            continue;
        }
        let age_ok = meta
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= SESSION_TRANSFER_MAX_AGE);
        if !age_ok {
            results.push(SessionTransferScannedEntry {
                path,
                status: SessionTransferFileStatus::ProtectedInUse {
                    reason: "距最后修改未满 6 小时保留时限，可能仍有传输续接".to_string(),
                    size_bytes: meta.len(),
                },
            });
            continue;
        }
        results.push(SessionTransferScannedEntry {
            path,
            status: SessionTransferFileStatus::CleanableStale {
                kind_label,
                fingerprint: crate::fs_util::FileFingerprint::from_metadata(&meta),
                size_bytes: meta.len(),
            },
        });
    }
    results.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(results)
}

/// 在目录互斥与导入锁保护下重新核对归属、指纹、年龄与占用后永久删除单个 `.part` 文件。
pub(crate) fn delete_verified_transfer_file(
    home: &Path,
    target_path: &Path,
    expected: &crate::fs_util::FileFingerprint,
) -> std::io::Result<DeleteTransferOutcome> {
    let Some((kind, transfer_id)) = target_path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(parse_known_transfer_part_name)
    else {
        return Ok(DeleteTransferOutcome::Skipped(
            "目标不是已知会话传输 .part 文件".to_string(),
        ));
    };
    let import_lock = if matches!(kind, TransferKind::Import) {
        import_transfer_lock(&transfer_id.to_string()).ok()
    } else {
        None
    };
    let _import_guard = import_lock
        .as_ref()
        .map(|lock| lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()));
    let _directory_guard = transfer_directory_lock();

    let meta = match crate::fs_util::ensure_managed_non_symlink_path(home, target_path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            unregister_active_transfer(target_path);
            return Ok(DeleteTransferOutcome::Skipped(
                "暂存文件已不存在".to_string(),
            ));
        }
        Err(error) => {
            return Ok(DeleteTransferOutcome::Skipped(format!(
                "路径核验未通过：{error}"
            )));
        }
    };
    if !meta.is_file() {
        return Ok(DeleteTransferOutcome::Skipped(
            "目标已不再是普通文件".to_string(),
        ));
    }
    let current_fp = crate::fs_util::FileFingerprint::from_metadata(&meta);
    if &current_fp != expected {
        return Ok(DeleteTransferOutcome::Skipped(
            "扫描后暂存文件已被修改或替换".to_string(),
        ));
    }
    let now = SystemTime::now();
    if let Some(reason) = active_transfer_busy_reason(target_path, now) {
        return Ok(DeleteTransferOutcome::Skipped(reason.to_string()));
    }
    if transfer_file_lock_contended(target_path) {
        return Ok(DeleteTransferOutcome::Skipped(
            "暂存文件已被重新占用".to_string(),
        ));
    }
    let age_ok = meta
        .modified()
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_some_and(|age| age >= SESSION_TRANSFER_MAX_AGE);
    if !age_ok {
        return Ok(DeleteTransferOutcome::Skipped(
            "暂存文件最后修改时间已更新，未满 6 小时".to_string(),
        ));
    }
    fs::remove_file(target_path)?;
    unregister_active_transfer(target_path);
    Ok(DeleteTransferOutcome::Cleaned(meta.len()))
}

pub(crate) fn checked_rollout_path(home: &Path, rollout_path: &Path) -> Result<PathBuf> {
    let canonical_home = home
        .canonicalize()
        .with_context(|| format!("找不到 Codex 数据目录：{}", home.display()))?;
    let canonical_rollout = rollout_path
        .canonicalize()
        .with_context(|| format!("找不到会话数据文件：{}", rollout_path.display()))?;
    if !canonical_rollout.starts_with(&canonical_home) {
        anyhow::bail!("会话数据文件不在 Codex 数据目录内，已拒绝导出");
    }
    Ok(canonical_rollout)
}

fn canonical_project_path(project_path: &str) -> Result<PathBuf> {
    let path = PathBuf::from(project_path.trim());
    if project_path.trim().is_empty() || !path.is_absolute() {
        anyhow::bail!("只能将会话导入本地项目目录");
    }
    let canonical = path
        .canonicalize()
        .with_context(|| format!("找不到项目目录：{}", path.display()))?;
    if !canonical.is_dir() {
        anyhow::bail!("导入目标不是目录：{}", canonical.display());
    }
    Ok(canonical)
}

fn imported_rollout_path(home: &Path, session_id: &str) -> PathBuf {
    home.join("sessions").join("imported").join(format!(
        "rollout-{}-{}-{session_id}.jsonl",
        timestamp_millis(),
        Uuid::new_v4()
    ))
}

fn validate_import_session_id(session_id: &str) -> Result<()> {
    if matches!(session_id, "." | "..")
        || session_id.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
        })
    {
        anyhow::bail!("会话 ID 包含不安全的文件名字符");
    }
    Ok(())
}

fn has_table(db: &Connection, table: &str) -> Result<bool> {
    Ok(db
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
            params![table],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false))
}

use crate::session_metadata::normalize_session_id;

fn short_session_id(value: &str) -> String {
    value
        .chars()
        .filter(|character| *character != '-')
        .take(8)
        .collect()
}

fn safe_filename(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|character| {
            if character.is_control()
                || matches!(
                    character,
                    '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
            {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    let sanitized = sanitized.trim().trim_matches('.').trim();
    if sanitized.is_empty() {
        "未命名会话".to_string()
    } else {
        // 为文件前后缀、批量序号和保存时的临时扩展名留出空间。
        sanitized[..sanitized.floor_char_boundary(192)]
            .chars()
            .take(80)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use rusqlite::params;
    use tempfile::tempdir;

    #[test]
    fn rollout_identity_must_match_bundle_before_import() {
        for rollout in [
            r#"{"type":"session_meta"}"#,
            r#"{"type":"session_meta","payload":false}"#,
            r#"{"type":"session_meta","payload":{"id":"other"}}"#,
            r#"{"type":"session_meta","payload":{"id":"source","thread_id":"other"}}"#,
            r#"{"type":"session_meta","payload":{"id":"source","session_id":"other"}}"#,
            r#"{"type":"session_meta","payload":{"id":"source","parent_thread_id":"parent","session_id":"other"}}"#,
            r#"{"type":"session_meta","payload":{"id":"source","parent_thread_id":"p","session_id":"p","source":{"subagent":{"thread_spawn":{"parent_thread_id":"other"}}}}}"#,
            r#"{"type":"session_meta","payload":{"id":"source","forked_from_id":"parent"}}
{"type":"session_meta","payload":{"id":"other"}}"#,
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"source\"}}\n{\"type\":\"session_meta\",\"payload\":{\"id\":\"source\"}}",
        ] {
            assert!(
                rewrite_rollout_to(
                    &mut Vec::new(),
                    rollout,
                    "source",
                    "copy",
                    "/project",
                    "openai"
                )
                .is_err(),
                "{rollout}"
            );
        }
        let mut output = Vec::new();
        rewrite_rollout_to(
            &mut output,
            r#"{"type":"session_meta","payload":{"id":"source","session_id":"source"}}"#,
            "source",
            "copy",
            "/project",
            "openai",
        )
        .unwrap();
        let metadata: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(metadata["payload"]["id"], "copy");
        assert_eq!(metadata["payload"]["session_id"], "copy");
    }

    #[test]
    fn import_preserves_parent_session_and_declared_ancestor_metadata() {
        let owner = json!({"type":"session_meta","payload":{
            "id":"child", "thread_id":"child", "session_id":"parent", "parent_thread_id":"parent",
            "source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}
        }});
        let parent = json!({"type":"session_meta","payload":{
            "id":"parent", "session_id":"parent", "model_provider":"original", "cwd":"/parent"
        }});
        let mut output = Vec::new();
        rewrite_rollout_to(
            &mut output,
            &format!("{owner}\n{parent}\n{owner}\n"),
            "child",
            "copy",
            "/project",
            "relay",
        )
        .unwrap();
        let records = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records[1], parent);
        for meta in [&records[0], &records[2]] {
            assert_eq!(meta["payload"]["id"], "copy");
            assert_eq!(meta["payload"]["thread_id"], "copy");
            assert_eq!(meta["payload"]["session_id"], "parent");
            assert_eq!(meta["payload"]["model_provider"], "relay");
            assert_eq!(meta["payload"]["cwd"], "/project");
        }
    }

    #[test]
    fn imported_rollout_paths_are_unique_and_keep_the_session_suffix() {
        let home = tempdir().unwrap();
        let session_id = Uuid::new_v4().to_string();
        let first = imported_rollout_path(home.path(), &session_id);
        assert_ne!(first, imported_rollout_path(home.path(), &session_id));
        assert!(
            first
                .to_string_lossy()
                .ends_with(&format!("-{session_id}.jsonl"))
        );
    }

    #[test]
    #[cfg(unix)]
    fn transfer_files_and_existing_directory_are_private() {
        let home = tempdir().unwrap();
        create_thread_db(home.path(), "private-thread", home.path(), "Private");
        let directory = home.path().join(SESSION_TRANSFER_DIR);
        fs::create_dir_all(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();
        let export = start_export_transfer(home.path(), "private-thread").unwrap();
        let import = start_import_transfer(home.path()).unwrap();
        assert_eq!(
            fs::metadata(directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        for (kind, id) in [
            (TransferKind::Export, export.transfer_id),
            (TransferKind::Import, import.transfer_id),
        ] {
            let path = transfer_path(home.path(), kind, &id).unwrap();
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert!(
                create_transfer_file(&path).is_err(),
                "existing transfer must not be truncated"
            );
        }
    }

    #[test]
    fn streaming_bundle_reader_keeps_rollout_out_of_the_metadata_allocation() {
        let data = br#"{"format":"codey.session","version":1,"exportedAtMs":0,"thread":{"id":"session","rollout":"nested-value"},"rollout":"first\nquote: \"ok\"\nunicode: \ud83d\ude80"}"#;
        let mut input = BufReader::new(data.as_slice());

        let metadata = read_session_bundle_metadata(&mut input).unwrap();
        let mut rollout = JsonStringReader::new(input);
        let mut decoded = String::new();
        rollout.read_to_string(&mut decoded).unwrap();

        assert_eq!(metadata.thread["rollout"], "nested-value");
        assert_eq!(decoded, "first\nquote: \"ok\"\nunicode: 🚀");
        rollout.finish_document().unwrap();
    }

    #[test]
    fn transfer_directory_capacity_bounds_files_and_total_bytes() {
        let too_many = TransferDirectoryUsage {
            files: SESSION_TRANSFER_MAX_ACTIVE_FILES,
            bytes: 0,
        };
        assert!(ensure_transfer_capacity(too_many, 1, 0).is_err());

        let nearly_full = TransferDirectoryUsage {
            files: 1,
            bytes: SESSION_TRANSFER_TOTAL_MAX_BYTES - 1,
        };
        assert!(ensure_transfer_capacity(nearly_full, 0, 1).is_ok());
        assert!(ensure_transfer_capacity(nearly_full, 0, 2).is_err());
    }

    #[test]
    fn imported_session_ids_must_be_safe_filename_components() {
        assert!(validate_import_session_id("01900000-0000-7000-8000-000000000001").is_ok());
        for session_id in ["../escape", "nested/id", "nested\\id", "bad\0id"] {
            assert!(validate_import_session_id(session_id).is_err());
        }
    }

    fn create_thread_db(home: &Path, session_id: &str, cwd: &Path, title: &str) -> PathBuf {
        fs::create_dir_all(home).unwrap();
        let db_path = home.join("state_5.sqlite");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY,
                rollout_path TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                source TEXT NOT NULL,
                model_provider TEXT NOT NULL,
                cwd TEXT NOT NULL,
                title TEXT NOT NULL,
                sandbox_policy TEXT NOT NULL,
                approval_mode TEXT NOT NULL,
                tokens_used INTEGER NOT NULL DEFAULT 0,
                archived INTEGER NOT NULL DEFAULT 0,
                archived_at INTEGER,
                preview TEXT NOT NULL DEFAULT ''
            );",
        )
        .unwrap();
        let rollout_path = home
            .join("sessions")
            .join(format!("rollout-{session_id}.jsonl"));
        fs::create_dir_all(rollout_path.parent().unwrap()).unwrap();
        fs::write(
            &rollout_path,
            format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session_id}\",\"session_id\":\"{session_id}\",\"cwd\":{}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[]}}}}\n",
                serde_json::to_string(&cwd.to_string_lossy()).unwrap()
            ),
        )
        .unwrap();
        db.execute(
            "INSERT INTO threads (
                id, rollout_path, created_at, updated_at, source, model_provider, cwd,
                title, sandbox_policy, approval_mode, tokens_used, archived, preview
             ) VALUES (?1, ?2, 10, 20, 'vscode', 'openai', ?3, ?4, '{}', 'never', 7, 0, ?4)",
            params![
                session_id,
                rollout_path.to_string_lossy(),
                cwd.to_string_lossy(),
                title
            ],
        )
        .unwrap();
        db_path
    }

    fn export_via_chunks(home: &Path, session_id: &str) -> (SessionExportStartResult, Vec<u8>) {
        let export = start_export_transfer(home, session_id).unwrap();
        let mut data = Vec::with_capacity(usize::try_from(export.size).unwrap());
        let mut offset = 0;
        while offset < export.size {
            let chunk = read_export_transfer_chunk(home, &export.transfer_id, offset).unwrap();
            assert_eq!(chunk.offset, offset);
            data.extend(
                base64::engine::general_purpose::STANDARD
                    .decode(&chunk.data)
                    .unwrap(),
            );
            offset = chunk.next_offset;
            assert_eq!(chunk.done, offset == export.size);
        }
        finish_export_transfer(home, &export.transfer_id).unwrap();
        assert_eq!(data.len() as u64, export.size);
        (export, data)
    }

    fn import_via_chunks(home: &Path, project_path: &str, data: &[u8]) -> SessionImportResult {
        let import = start_import_transfer(home).unwrap();
        let mut offset = 0;
        for chunk in data.chunks(SESSION_TRANSFER_CHUNK_BYTES) {
            let encoded = base64::engine::general_purpose::STANDARD.encode(chunk);
            let progress =
                append_import_transfer_chunk(home, &import.transfer_id, offset, &encoded).unwrap();
            offset = progress.next_offset;
        }
        finish_import_transfer(home, project_path, &import.transfer_id).unwrap()
    }

    #[test]
    fn exported_rollouts_follow_compression_migrations_and_round_trip() {
        let source = tempdir().unwrap();
        let home = source.path();
        let id = "01900000-0000-7000-8000-000000000001";
        let db = Connection::open(create_thread_db(home, id, home, "压缩会话")).unwrap();
        let plain = home.join("sessions").join(format!("rollout-{id}.jsonl"));
        let compressed = plain.with_extension("jsonl.zst");
        let original = fs::read_to_string(&plain).unwrap();
        let body =
            format!("{original}{{\"type\":\"event_msg\",\"payload\":{{\"message\":\"中文\"}}}}\n");
        let split = body.find('中').unwrap() + 1;
        let mut frames = zstd::encode_all(&body.as_bytes()[..split], 1).unwrap();
        frames.extend(zstd::encode_all(&body.as_bytes()[split..], 1).unwrap());
        fs::write(&compressed, frames).unwrap();

        let export = || {
            let (_, bytes) = export_via_chunks(home, id);
            serde_json::from_slice::<Value>(&bytes).unwrap()["rollout"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(export(), original);
        fs::remove_file(&plain).unwrap();
        assert_eq!(export(), body);
        db.execute(
            "UPDATE threads SET rollout_path=?1",
            params![compressed.strip_prefix(home).unwrap().to_str().unwrap()],
        )
        .unwrap();
        let (_, bytes) = export_via_chunks(home, id);
        let target = tempdir().unwrap();
        create_thread_db(target.path(), "seed", target.path(), "已有会话");
        let imported = import_via_chunks(target.path(), target.path().to_str().unwrap(), &bytes);
        assert_eq!(imported.session_id, id);
        let (_, reexport) = export_via_chunks(target.path(), id);
        let bundle: Value = serde_json::from_slice(&reexport).unwrap();
        assert!(bundle["rollout"].as_str().unwrap().contains("中文"));

        fs::write(&plain, &original).unwrap();
        assert_eq!(export(), body);
        fs::remove_file(compressed).unwrap();
        assert_eq!(export(), original);
    }

    #[test]
    fn export_checks_identity_in_both_formats_and_limits_decompressed_records() {
        let source = tempdir().unwrap();
        let home = source.path();
        let db =
            Connection::open(create_thread_db(home, "test", home, &"长标题".repeat(40))).unwrap();
        let plain = home.join("sessions/rollout-test.jsonl");
        let compressed = plain.with_extension("JSONL.ZST");
        let original = fs::read(&plain).unwrap();
        let wrong_id = br#"{"type":"session_meta","payload":{"id":"other"}}"#;
        fs::write(&plain, wrong_id).unwrap();
        assert!(
            start_export_transfer(home, "test")
                .unwrap_err()
                .to_string()
                .contains("ID 与索引不一致")
        );
        db.execute(
            "UPDATE threads SET rollout_path=?1",
            params![compressed.to_str().unwrap()],
        )
        .unwrap();
        fs::write(&plain, &original).unwrap();
        fs::write(&compressed, zstd::encode_all(&wrong_id[..], 1).unwrap()).unwrap();
        assert!(
            start_export_transfer(home, "test")
                .unwrap_err()
                .to_string()
                .contains("ID 与索引不一致")
        );
        let huge = std::io::repeat(b' ').take(SESSION_ROLLOUT_RECORD_MAX_BYTES + 1);
        fs::write(&compressed, zstd::encode_all(huge, 1).unwrap()).unwrap();
        assert!(
            start_export_transfer(home, "test")
                .unwrap_err()
                .to_string()
                .contains("单条记录超过安全上限")
        );
        assert_eq!(
            fs::read_dir(home.join(SESSION_TRANSFER_DIR))
                .unwrap()
                .count(),
            0
        );
        fs::write(&compressed, zstd::encode_all(&original[..], 1).unwrap()).unwrap();
        let (export, _) = export_via_chunks(home, "test");
        assert!(format!("123-{}.crswap", export.filename).len() <= 255);
    }

    #[test]
    fn export_rejects_metadata_that_cannot_be_imported() {
        let source = tempdir().unwrap();
        let home = source.path();
        let db = Connection::open(create_thread_db(home, "test", home, "会话")).unwrap();
        db.execute(
            "UPDATE threads SET preview=?1",
            params!["x".repeat(SESSION_BUNDLE_METADATA_MAX_BYTES)],
        )
        .unwrap();
        let error = start_export_transfer(home, "test").unwrap_err();
        assert!(error.to_string().contains("元数据超过安全上限"));
        assert_eq!(
            fs::read_dir(home.join(SESSION_TRANSFER_DIR))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn incomplete_compressed_exports_fail_and_leave_no_transfer() {
        let source = tempdir().unwrap();
        let home = source.path();
        create_thread_db(home, "test", home, "损坏会话");
        let plain = home.join("sessions/rollout-test.jsonl");
        let compressed = plain.with_extension("jsonl.zst");
        let mut frames = zstd::encode_all(&fs::read(&plain).unwrap()[..], 1).unwrap();
        fs::remove_file(plain).unwrap();
        frames.extend(zstd::encode_all(&b"{}\n"[..], 1).unwrap());
        frames.pop();
        for bytes in [vec![], b"not zstd".to_vec(), frames] {
            fs::write(&compressed, bytes).unwrap();
            assert!(start_export_transfer(home, "test").is_err());
            assert_eq!(
                fs::read_dir(home.join(SESSION_TRANSFER_DIR))
                    .unwrap()
                    .count(),
                0
            );
        }
    }

    #[test]
    fn exports_and_imports_a_portable_session_bundle() {
        let source = tempdir().unwrap();
        let source_project = tempdir().unwrap();
        let source_id = "01900000-0000-7000-8000-000000000001";
        create_thread_db(
            source.path(),
            source_id,
            source_project.path(),
            "可移植会话",
        );
        let (exported, data) = export_via_chunks(source.path(), source_id);
        assert_eq!(exported.status, "ready");
        assert!(exported.filename.starts_with("Codey会话-"));
        assert!(exported.filename.ends_with(".codey-session.json"));

        let target = tempdir().unwrap();
        let seed_project = tempdir().unwrap();
        create_thread_db(
            target.path(),
            "01900000-0000-7000-8000-000000000002",
            seed_project.path(),
            "已有会话",
        );
        let imported_project = tempdir().unwrap();
        let imported = import_via_chunks(
            target.path(),
            imported_project.path().to_str().unwrap(),
            &data,
        );
        assert_eq!(imported.session_id, source_id);
        assert!(!imported.duplicated);

        let db = Connection::open(target.path().join("state_5.sqlite")).unwrap();
        let row = db
            .query_row(
                "SELECT cwd, title, model_provider, rollout_path, created_at FROM threads WHERE id=?1",
                params![source_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            PathBuf::from(&row.0),
            imported_project.path().canonicalize().unwrap()
        );
        assert_eq!(row.1, "可移植会话");
        assert_eq!(row.2, "openai");
        assert!(row.4 > 20);
        let rollout = fs::read_to_string(row.3).unwrap();
        let session_meta: Value = serde_json::from_str(rollout.lines().next().unwrap()).unwrap();
        assert_eq!(
            PathBuf::from(session_meta["payload"]["cwd"].as_str().unwrap()),
            imported_project.path().canonicalize().unwrap()
        );
        assert_eq!(
            session_meta["payload"]["model_provider"].as_str(),
            Some("openai")
        );
        assert!(rollout.contains(source_id));
    }

    #[test]
    fn rejected_import_leaves_existing_files_and_database_unchanged() {
        let home = tempdir().unwrap();
        let project = tempdir().unwrap();
        let session_id = "01900000-0000-7000-8000-000000000003";
        let database = create_thread_db(home.path(), session_id, project.path(), "existing");
        let original_path = home
            .path()
            .join("sessions")
            .join(format!("rollout-{session_id}.jsonl"));
        let original = fs::read(&original_path).unwrap();
        let (_, data) = export_via_chunks(home.path(), session_id);
        let mut bundle: Value = serde_json::from_slice(&data).unwrap();
        bundle["rollout"] = json!("{\"type\":\"session_meta\",\"payload\":{\"id\":\"other\"}}\n");
        let data = format!(
            "{{\"format\":{},\"version\":{},\"thread\":{},\"rollout\":{}}}",
            bundle["format"], bundle["version"], bundle["thread"], bundle["rollout"]
        );
        let transfer = start_import_transfer(home.path()).unwrap();
        append_import_transfer_chunk(
            home.path(),
            &transfer.transfer_id,
            0,
            &base64::engine::general_purpose::STANDARD.encode(data.as_bytes()),
        )
        .unwrap();
        let error = finish_import_transfer(
            home.path(),
            project.path().to_str().unwrap(),
            &transfer.transfer_id,
        )
        .unwrap_err();
        assert!(format!("{error:#}").contains("会话元数据 ID 与索引不一致"));
        assert_eq!(fs::read(original_path).unwrap(), original);
        assert_eq!(
            fs::read_dir(home.path().join("sessions/imported"))
                .unwrap()
                .count(),
            0
        );
        let database = Connection::open(database).unwrap();
        assert_eq!(
            database
                .query_row("SELECT COUNT(*) FROM threads", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn imports_a_duplicate_as_a_new_session() {
        let home = tempdir().unwrap();
        let project = tempdir().unwrap();
        let session_id = "01900000-0000-7000-8000-000000000003";
        create_thread_db(home.path(), session_id, project.path(), "重复会话");
        let (_, data) = export_via_chunks(home.path(), session_id);
        let imported = import_via_chunks(home.path(), project.path().to_str().unwrap(), &data);
        assert!(imported.duplicated);
        assert_ne!(imported.session_id, session_id);
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM threads", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            2
        );
        let rollout_path = db
            .query_row(
                "SELECT rollout_path FROM threads WHERE id=?1",
                params![imported.session_id],
                |row| row.get::<_, String>(0),
            )
            .unwrap();
        let rollout = fs::read_to_string(rollout_path).unwrap();
        assert!(rollout.contains(&imported.session_id));
        assert!(!rollout.contains(session_id));
    }

    #[test]
    fn imports_from_the_tasks_header_using_the_exported_project() {
        let source = tempdir().unwrap();
        let source_project = tempdir().unwrap();
        let source_id = "01900000-0000-7000-8000-000000000004";
        create_thread_db(
            source.path(),
            source_id,
            source_project.path(),
            "待导入会话",
        );
        let (_, data) = export_via_chunks(source.path(), source_id);

        let target = tempdir().unwrap();
        let seed_project = tempdir().unwrap();
        let target_id = "01900000-0000-7000-8000-000000000005";
        create_thread_db(target.path(), target_id, seed_project.path(), "已有任务");

        let imported = import_via_chunks(target.path(), "", &data);
        assert_eq!(
            PathBuf::from(&imported.project_path),
            source_project.path().canonicalize().unwrap()
        );
        let db = Connection::open(target.path().join("state_5.sqlite")).unwrap();
        let cwd = db
            .query_row(
                "SELECT cwd FROM threads WHERE id=?1",
                params![imported.session_id],
                |row| row.get::<_, String>(0),
            )
            .unwrap();
        assert_eq!(
            PathBuf::from(cwd),
            source_project.path().canonicalize().unwrap()
        );
    }

    #[test]
    fn chunked_transfer_round_trips_a_multi_chunk_session_and_cleans_up() {
        let source = tempdir().unwrap();
        let source_project = tempdir().unwrap();
        let source_id = "01900000-0000-7000-8000-000000000006";
        create_thread_db(
            source.path(),
            source_id,
            source_project.path(),
            "分块传输会话",
        );
        let source_rollout = source
            .path()
            .join("sessions")
            .join(format!("rollout-{source_id}.jsonl"));
        let mut rollout = fs::OpenOptions::new()
            .append(true)
            .open(&source_rollout)
            .unwrap();
        serde_json::to_writer(
            &mut rollout,
            &json!({
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "text": "x".repeat(SESSION_TRANSFER_CHUNK_BYTES * 3),
                },
            }),
        )
        .unwrap();
        rollout.write_all(b"\n").unwrap();
        rollout.sync_all().unwrap();

        let target = tempdir().unwrap();
        let seed_project = tempdir().unwrap();
        create_thread_db(
            target.path(),
            "01900000-0000-7000-8000-000000000007",
            seed_project.path(),
            "已有会话",
        );
        let imported_project = tempdir().unwrap();

        let export = start_export_transfer(source.path(), source_id).unwrap();
        let import = start_import_transfer(target.path()).unwrap();
        let export_path =
            transfer_path(source.path(), TransferKind::Export, &export.transfer_id).unwrap();
        let import_path =
            transfer_path(target.path(), TransferKind::Import, &import.transfer_id).unwrap();
        assert!(export_path.exists());
        assert!(import_path.exists());

        let mut offset = 0;
        let mut chunks = 0;
        while offset < export.size {
            let chunk =
                read_export_transfer_chunk(source.path(), &export.transfer_id, offset).unwrap();
            assert_eq!(chunk.offset, offset);
            let progress = append_import_transfer_chunk(
                target.path(),
                &import.transfer_id,
                offset,
                &chunk.data,
            )
            .unwrap();
            assert_eq!(progress.next_offset, chunk.next_offset);
            offset = chunk.next_offset;
            chunks += 1;
            assert_eq!(chunk.done, offset == export.size);
        }
        assert!(chunks >= 3);

        finish_export_transfer(source.path(), &export.transfer_id).unwrap();
        assert!(!export_path.exists());
        let imported = finish_import_transfer(
            target.path(),
            imported_project.path().to_str().unwrap(),
            &import.transfer_id,
        )
        .unwrap();
        assert_eq!(imported.session_id, source_id);
        assert!(!imported.duplicated);
        assert!(!import_path.exists());

        let db = Connection::open(target.path().join("state_5.sqlite")).unwrap();
        let rollout_path = db
            .query_row(
                "SELECT rollout_path FROM threads WHERE id=?1",
                params![source_id],
                |row| row.get::<_, String>(0),
            )
            .unwrap();
        let imported_rollout = fs::read_to_string(rollout_path).unwrap();
        assert!(imported_rollout.contains(&"x".repeat(SESSION_TRANSFER_CHUNK_BYTES)));
    }

    #[test]
    fn import_transfer_rejects_out_of_order_chunks_and_abort_removes_the_file() {
        let home = tempdir().unwrap();
        let transfer = start_import_transfer(home.path()).unwrap();
        let path = transfer_path(home.path(), TransferKind::Import, &transfer.transfer_id).unwrap();
        assert!(path.exists());

        let encoded = base64::engine::general_purpose::STANDARD.encode(b"chunk");
        let error = append_import_transfer_chunk(home.path(), &transfer.transfer_id, 1, &encoded)
            .unwrap_err();
        assert!(error.to_string().contains("会话导入分块顺序不一致"));
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);

        abort_import_transfer(home.path(), &transfer.transfer_id).unwrap();
        assert!(!path.exists());
        abort_import_transfer(home.path(), &transfer.transfer_id).unwrap();
    }

    #[test]
    fn concurrent_import_chunks_with_the_same_offset_cannot_both_commit() {
        let home = tempdir().unwrap();
        let transfer = start_import_transfer(home.path()).unwrap();
        let barrier = Arc::new(std::sync::Barrier::new(3));
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"chunk");
        let mut uploads = Vec::new();
        for _ in 0..2 {
            let home = home.path().to_path_buf();
            let transfer_id = transfer.transfer_id.clone();
            let encoded = encoded.clone();
            let barrier = Arc::clone(&barrier);
            uploads.push(std::thread::spawn(move || {
                barrier.wait();
                append_import_transfer_chunk(&home, &transfer_id, 0, &encoded)
            }));
        }
        barrier.wait();
        let results = uploads
            .into_iter()
            .map(|upload| upload.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(results.iter().filter(|result| result.is_err()).count(), 1);

        let path = transfer_path(home.path(), TransferKind::Import, &transfer.transfer_id).unwrap();
        assert_eq!(fs::read(path).unwrap(), b"chunk");
        abort_import_transfer(home.path(), &transfer.transfer_id).unwrap();
    }

    #[test]
    fn session_meta_record_with_a_non_object_payload_is_rejected() {
        let mut output = Vec::new();
        let result = rewrite_rollout_to(
            &mut output,
            "{\"type\":\"session_meta\",\"payload\":null}\n",
            "old-session",
            "new-session",
            "/tmp/project",
            "provider",
        );
        assert!(result.is_err());
        assert!(output.is_empty());
    }

    #[test]
    fn limited_writer_never_crosses_its_byte_budget() {
        let mut output = Vec::new();
        {
            let mut writer = LimitedWriter::new(&mut output, 4);
            writer.write_all(b"1234").unwrap();
            assert_eq!(writer.written(), 4);
            assert!(writer.write_all(b"5").is_err());
            assert_eq!(writer.written(), 4);
        }
        assert_eq!(output, b"1234");
    }

    #[test]
    fn streams_json_string_escaping_without_changing_the_bundle_format() {
        let value = "\"\\\u{0000}\u{0008}\u{000c}\n\r\t\u{001f}中文";
        let mut output = Vec::new();
        output.push(b'"');
        write_json_string_content(&mut output, value).unwrap();
        output.push(b'"');
        assert_eq!(
            String::from_utf8(output).unwrap(),
            serde_json::to_string(value).unwrap()
        );
    }
}
