use std::collections::{HashMap, HashSet, hash_map::DefaultHasher};
use std::fs::File;
use std::hash::{Hash, Hasher};
#[cfg(any(windows, target_os = "macos", test))]
use std::io::Write;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
#[cfg(any(windows, target_os = "macos", test))]
use std::sync::{Arc, Weak};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail};
use codey_runtime_core::codex_sqlite::codex_session_db_paths_from_home;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json, value::RawValue};

const ROLLOUT_READ_BUFFER_BYTES: usize = 64 * 1024;

// Only model metadata leaves this module; conversation items are never returned.
fn validate_thread_id(thread_id: &str) -> Result<()> {
    if thread_id.is_empty()
        || thread_id.len() > 128
        || !thread_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        bail!("无效的会话标识");
    }
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ConfirmedModel {
    thread_id: String,
    model: String,
    provider: Option<String>,
    selected_at_ms: i64,
    #[serde(
        default,
        deserialize_with = "present_value",
        skip_serializing_if = "Option::is_none"
    )]
    reasoning_effort: Option<Value>,
}

fn present_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

pub(crate) fn valid_reasoning_effort(value: &Value) -> bool {
    value.is_null()
        || value.as_str().is_some_and(|v| {
            matches!(
                v,
                "none"
                    | "minimal"
                    | "low"
                    | "medium"
                    | "high"
                    | "xhigh"
                    | "max"
                    | "ultra"
                    | "persistent"
            )
        })
}

fn model_response(
    thread_id: &str,
    model: &str,
    provider: &Option<String>,
    effort: Option<&Value>,
) -> Value {
    let mut result =
        json!({"status":"ok", "threadId":thread_id, "model":model, "modelProvider":provider});
    if let Some(effort) = effort.filter(|v| valid_reasoning_effort(v)) {
        result["reasoningEffort"] = effort.clone();
    }
    result
}

fn valid_model_field(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && value == value.trim()
        && !value.chars().any(char::is_control)
}

fn confirmed_model(home: &Path, thread_id: &str) -> Result<Option<ConfirmedModel>> {
    let store = home.join("codey-session-models");
    match std::fs::symlink_metadata(&store) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => {
            checked_path(home, &store)?;
        }
    }
    let path = store.join(format!("{thread_id}.json"));
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(metadata) if metadata.file_type().is_symlink() => bail!("会话模型记录不能是符号链接"),
        Ok(_) => {}
    }
    let record: ConfirmedModel = serde_json::from_slice(&crate::fs_util::read_bounded(
        &checked_path(home, &path)?,
        16 * 1024,
    )?)?;
    if record.thread_id != thread_id
        || !valid_model_field(&record.model)
        || record
            .provider
            .as_deref()
            .is_some_and(|v| !valid_model_field(v))
        || record.selected_at_ms <= 0
        || record
            .reasoning_effort
            .as_ref()
            .is_some_and(|v| !valid_reasoning_effort(v))
        || record.selected_at_ms
            > crate::chrono::Utc::now()
                .timestamp_millis()
                .saturating_add(300_000)
    {
        bail!("无效的已确认会话模型记录");
    }
    Ok(Some(record))
}

#[cfg(any(windows, target_os = "macos", test))]
fn settings_write_lock(path: &Path) -> Result<Arc<Mutex<()>>> {
    type WriteLocks = std::collections::HashMap<PathBuf, Weak<Mutex<()>>>;
    static LOCKS: OnceLock<Mutex<WriteLocks>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| anyhow::anyhow!("会话模型写入锁损坏"))?;
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(path).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(path.to_owned(), Arc::downgrade(&lock));
    Ok(lock)
}

// 仅接收 app-server 已确认的设置通知，未发送消息的模型选择也能跨重启保留。
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn remember_settings(
    home: &Path,
    thread_id: &str,
    model: &str,
    provider: Option<&str>,
    selected_at_ms: Option<i64>,
    reasoning_effort: Option<&Value>,
) -> Result<()> {
    remember_settings_with_lock_timeout(
        home,
        thread_id,
        model,
        provider,
        selected_at_ms,
        reasoning_effort,
        std::time::Duration::from_secs(2),
    )
}

#[cfg(any(windows, target_os = "macos", test))]
fn remember_settings_with_lock_timeout(
    home: &Path,
    thread_id: &str,
    model: &str,
    provider: Option<&str>,
    selected_at_ms: Option<i64>,
    reasoning_effort: Option<&Value>,
    file_lock_timeout: std::time::Duration,
) -> Result<()> {
    validate_thread_id(thread_id)?;
    let model = model.trim();
    let provider = provider.map(str::trim);
    if !valid_model_field(model) || provider.is_some_and(|v| !valid_model_field(v)) {
        bail!("无效的会话模型设置");
    }
    if reasoning_effort.is_some_and(|v| !valid_reasoning_effort(v)) {
        bail!("无效的推理强度设置");
    }
    let home = home.canonicalize().context("找不到 Codex 数据目录")?;
    let now = crate::chrono::Utc::now().timestamp_millis();
    let selected_at_ms = selected_at_ms
        .filter(|v| *v > 0 && *v <= now.saturating_add(300_000))
        .unwrap_or(now);
    let store = home.join("codey-session-models");
    // 同进程通知按会话排队，磁盘同步耗时不占用其他通知的跨进程锁等待额度。
    let local_lock = settings_write_lock(&store.join(format!("{thread_id}.lock")))?;
    let _local_guard = local_lock
        .lock()
        .map_err(|_| anyhow::anyhow!("会话模型写入锁损坏"))?;
    if confirmed_model(&home, thread_id)?.is_some_and(|old| old.selected_at_ms > selected_at_ms) {
        return Ok(());
    }
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    match builder.create(&store) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let store = checked_path(&home, &store)?;
    let lock_path = store.join(format!("{thread_id}.lock"));
    match std::fs::symlink_metadata(&lock_path) {
        Ok(metadata) if !metadata.is_file() || metadata.file_type().is_symlink() => {
            bail!("无效的会话模型锁文件")
        }
        Ok(_) => {
            checked_path(&home, &lock_path)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(&lock_path)?;
    crate::fs_util::acquire_exclusive_lock_with_timeout(
        &lock,
        &lock_path,
        file_lock_timeout,
        std::time::Duration::from_millis(10),
        || "等待会话模型写入超时".to_owned(),
        || "无法锁定会话模型记录".to_owned(),
    )?;
    if confirmed_model(&home, thread_id)?.is_some_and(|old| old.selected_at_ms > selected_at_ms) {
        return Ok(());
    }
    let record = ConfirmedModel {
        thread_id: thread_id.to_owned(),
        model: model.to_owned(),
        provider: provider.map(str::to_owned),
        selected_at_ms,
        reasoning_effort: reasoning_effort.cloned(),
    };
    let mut temporary = tempfile::NamedTempFile::new_in(&store)?;
    serde_json::to_writer(&mut temporary, &record)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(store.join(format!("{thread_id}.json")))?;
    let _ = File::open(&store).and_then(|directory| directory.sync_all());
    Ok(())
}

#[derive(Default)]
struct IndexedSessionModel {
    provider: Option<String>,
    conflicting_providers: bool,
    creator_account_id: Option<String>,
    model: Option<(String, Option<String>)>,
    rollout: Option<PathBuf>,
}

fn read_index(home: &Path, thread_id: &str) -> Result<IndexedSessionModel> {
    let mut index = IndexedSessionModel::default();
    for path in codex_session_db_paths_from_home(home) {
        if !path.is_file() {
            continue;
        }
        let path = checked_path(home, &path)?;
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        let columns = crate::sqlite_util::table_columns(&db, "threads")?;
        if !columns.contains("id") {
            continue;
        }
        let column = |name: &'static str| if columns.contains(name) { name } else { "NULL" };
        let sql = format!(
            "SELECT {}, {}, {}, {} FROM threads WHERE id=?1 LIMIT 1",
            column("model"),
            column("model_provider"),
            column("rollout_path"),
            column("creator_account_id")
        );
        let row = db
            .query_row(&sql, [thread_id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })
            .optional()?;
        if let Some((model, saved_provider, saved_rollout, creator)) = row {
            if let Some(provider) = saved_provider.as_ref().filter(|p| !p.trim().is_empty()) {
                if let Some(indexed) = &index.provider {
                    index.conflicting_providers |= indexed != provider;
                } else {
                    index.provider = Some(provider.clone());
                    index.creator_account_id = creator.filter(|id| !id.trim().is_empty());
                }
            }
            if index.model.is_none() {
                index.model = model
                    .filter(|m| !m.trim().is_empty())
                    .map(|model| (model, saved_provider));
            }
            index.rollout = saved_rollout.map(|p| home.join(p)).or(index.rollout);
        }
    }
    Ok(index)
}

pub(crate) struct SessionModelReader<'a> {
    home: PathBuf,
    thread_id: &'a str,
    index: IndexedSessionModel,
}

impl<'a> SessionModelReader<'a> {
    pub(crate) fn open(home: &Path, thread_id: &'a str) -> Result<Self> {
        validate_thread_id(thread_id)?;
        let home = home.canonicalize().context("找不到 Codex 数据目录")?;
        let index = read_index(&home, thread_id)?;
        Ok(Self {
            home,
            thread_id,
            index,
        })
    }

    pub(crate) fn provider(&self) -> Option<&str> {
        self.index
            .provider
            .as_deref()
            .filter(|_| !self.index.conflicting_providers)
    }

    #[cfg(any(windows, target_os = "macos", test))]
    pub(crate) fn matches_rollout_path(&self, path: &Path) -> Result<bool> {
        let Some(indexed) = &self.index.rollout else {
            return Ok(false);
        };
        Ok(path.is_absolute()
            && checked_path(&self.home, indexed)? == checked_path(&self.home, path)?)
    }

    pub(crate) fn native_route_provider_id(&self) -> Option<String> {
        self.index
            .creator_account_id
            .as_deref()
            .filter(|_| self.provider() == Some("openai"))
            .map(crate::config::official_profile_id)
    }

    pub(crate) fn read_model(&self) -> Result<Value> {
        let mut saved = read_saved_model(
            &self.home,
            self.thread_id,
            self.index.model.clone(),
            self.index.rollout.clone(),
        )?;
        if let Some(id) = self.native_route_provider_id() {
            saved["nativeRouteProviderId"] = id.into();
        }
        Ok(saved)
    }
}

pub(crate) fn read(home: &Path, thread_id: &str) -> Result<Value> {
    let session = SessionModelReader::open(home, thread_id)?;
    let mut response = session.read_model()?;
    // Paginated resume uses the indexed binding, not the provider from the
    // last turn (or from the original rollout header).
    if let Some(provider) = session.provider() {
        response["indexedModelProvider"] = provider.into();
    }
    Ok(response)
}

fn read_saved_model(
    home: &Path,
    thread_id: &str,
    saved_model: Option<(String, Option<String>)>,
    rollout: Option<PathBuf>,
) -> Result<Value> {
    let confirmed = confirmed_model(home, thread_id)?;
    // 恢复会话会刷新数据库中的模型；最后一轮记录才是实际使用的模型。
    // 只有文件确实不存在才允许回退，权限或其他读取错误必须返回。
    let rollout = match rollout {
        Some(path) => match std::fs::metadata(&path) {
            Ok(_) => Some(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        },
        None => None,
    };
    let fallback = || match confirmed
        .as_ref()
        .map(|c| (&c.model, &c.provider, c.reasoning_effort.as_ref()))
        .or_else(|| saved_model.as_ref().map(|(m, p)| (m, p, None)))
    {
        Some((model, provider, effort)) => model_response(thread_id, model, provider, effort),
        None => json!({"status":"missing", "threadId":thread_id}),
    };
    let rollout = match rollout {
        Some(path) => path,
        None => match crate::message_delete::find_rollout_file_by_session_id(home, thread_id)? {
            Some(path) => path,
            None => return Ok(fallback()),
        },
    };
    let path = checked_path(home, &rollout)?;
    let model = read_rollout_model(&path, thread_id)?;
    let Some((model, provider, timestamp, effort)) = model else {
        return Ok(fallback());
    };
    // 缺少可信时间的历史记录不能覆盖明确确认过的选择。
    if confirmed
        .as_ref()
        .is_some_and(|c| timestamp.is_none_or(|time| time <= c.selected_at_ms))
    {
        if let Some(confirmed) = confirmed.as_ref().filter(|c| {
            c.reasoning_effort.is_none()
                && crate::model_id::equal(&c.model, &model)
                && c.provider == provider
        }) {
            return Ok(model_response(
                thread_id,
                &confirmed.model,
                &confirmed.provider,
                effort.as_ref(),
            ));
        }
        return Ok(fallback());
    }
    Ok(model_response(
        thread_id,
        &model,
        &provider,
        effort.as_ref(),
    ))
}

type RolloutModelTuple = (String, Option<String>, Option<i64>, Option<Value>);

#[derive(Clone, Copy, PartialEq, Eq)]
struct RolloutFingerprint {
    len: u64,
    modified_ns: Option<u128>,
    head_tail_hash: u64,
}

#[derive(Default)]
struct RolloutModelCache {
    entries: HashMap<(PathBuf, String), (RolloutFingerprint, Option<RolloutModelTuple>, u64)>,
    next_order: u64,
}

static ROLLOUT_MODEL_CACHE: OnceLock<Mutex<RolloutModelCache>> = OnceLock::new();

fn rollout_fingerprint(file: &mut File) -> Result<RolloutFingerprint> {
    let metadata = file.metadata()?;
    let len = metadata.len();
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    let mut hasher = DefaultHasher::new();
    let mut buf = [0u8; 4096];
    let head_len = file.read(&mut buf)?;
    buf[..head_len].hash(&mut hasher);
    if len > 4096 {
        file.seek(SeekFrom::Start(len.saturating_sub(4096)))?;
        let tail_len = file.read(&mut buf)?;
        buf[..tail_len].hash(&mut hasher);
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(RolloutFingerprint {
        len,
        modified_ns,
        head_tail_hash: hasher.finish(),
    })
}

fn read_rollout_model(path: &Path, thread_id: &str) -> Result<Option<RolloutModelTuple>> {
    let mut file = File::open(path)?;
    let fingerprint = rollout_fingerprint(&mut file)?;
    let cache = ROLLOUT_MODEL_CACHE.get_or_init(|| Mutex::new(RolloutModelCache::default()));
    let key = (path.to_path_buf(), thread_id.to_owned());
    if let Ok(mut guard) = cache.lock() {
        let state = &mut *guard;
        if let Some((cached_fp, cached_model, order)) = state.entries.get_mut(&key)
            && *cached_fp == fingerprint
        {
            state.next_order = state.next_order.wrapping_add(1);
            *order = state.next_order;
            return Ok(cached_model.clone());
        }
    }
    let max_timestamp_ms = crate::chrono::Utc::now()
        .timestamp_millis()
        .saturating_add(300_000);
    let mut model = None;
    let mut session_provider = None;
    let mut identity = RolloutIdentity::default();
    let mut reader = BufReader::with_capacity(ROLLOUT_READ_BUFFER_BYTES, file);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let Some(record) = metadata_record(&line, "turn_context") else {
            identity.require_owner()?;
            continue;
        };
        if identity.observe(&record, thread_id)? {
            session_provider = record["payload"]["model_provider"]
                .as_str()
                .map(str::to_owned);
        }
        let applied_settings = own_settings(&record, thread_id);
        let payload = match record["type"].as_str() {
            Some("turn_context") if identity.owns_turn(&record, thread_id) => &record["payload"],
            Some("event_msg") if applied_settings => &record["payload"]["thread_settings"],
            _ => continue,
        };
        let Ok(payload) = serde_json::from_value::<MetadataPayload>(payload.clone()) else {
            continue;
        };
        if let Some(selected) = payload.model.filter(|m| !m.trim().is_empty()) {
            if applied_settings && payload.model_provider.is_some() {
                session_provider = payload.model_provider.clone();
            }
            model = Some((
                selected,
                payload.model_provider.or_else(|| session_provider.clone()),
                record["timestamp"]
                    .as_str()
                    .and_then(|value| crate::chrono::DateTime::parse_from_rfc3339(value).ok())
                    .map(|value| value.timestamp_millis())
                    .filter(|value| *value > 0 && *value <= max_timestamp_ms),
                payload
                    .effort
                    .or_else(|| {
                        payload
                            .collaboration_mode
                            .and_then(|mode| mode.pointer("/settings/reasoning_effort").cloned())
                    })
                    .filter(valid_reasoning_effort),
            ));
        }
    }
    identity.require_owner()?;
    if let Ok(mut guard) = cache.lock() {
        if guard.entries.len() >= 256
            && !guard.entries.contains_key(&key)
            && let Some(oldest_key) = guard
                .entries
                .iter()
                .min_by_key(|(_, (_, _, order))| *order)
                .map(|(k, _)| k.clone())
        {
            guard.entries.remove(&oldest_key);
        }
        guard.next_order = guard.next_order.wrapping_add(1);
        let order = guard.next_order;
        guard
            .entries
            .insert(key, (fingerprint, model.clone(), order));
    }
    Ok(model)
}

fn checked_path(home: &Path, path: &Path) -> Result<PathBuf> {
    let path = path.canonicalize()?;
    if !path.starts_with(home) {
        bail!("会话元数据不在 Codex 数据目录内");
    }
    Ok(path)
}

#[derive(Deserialize)]
struct MetadataRecordHeader<'a> {
    #[serde(default, rename = "type")]
    kind: Value,
    #[serde(borrow)]
    payload: Option<&'a RawValue>,
}

// 正文只做 JSON 结构扫描，避免为无关消息分配完整对象；归属检查仍覆盖整份文件。
fn metadata_record(line: &str, wanted_type: &str) -> Option<Value> {
    if !line.contains("\\u")
        && !line.contains("session_meta")
        && !line.contains(wanted_type)
        && !line.contains("thread_settings_applied")
    {
        return None;
    }
    if let Ok(header) = serde_json::from_str::<MetadataRecordHeader<'_>>(line) {
        match header.kind.as_str() {
            Some("session_meta") => {}
            Some(kind) if kind == wanted_type => {}
            Some("event_msg") => {
                if let Some(payload) = header.payload
                    && let Ok(event) =
                        serde_json::from_str::<MetadataRecordHeader<'_>>(payload.get())
                    && event.kind != "thread_settings_applied"
                {
                    return None;
                }
            }
            _ => return None,
        }
    }
    // 头部无法单独解析时保留完整解析的语义，包括 JSON 重复字段的处理。
    serde_json::from_str(line).ok()
}

#[derive(Default)]
pub(crate) struct RolloutIdentity {
    seen: bool,
    ancestors: HashSet<String>,
    current_session: bool,
}

fn own_settings(record: &Value, thread_id: &str) -> bool {
    record["type"] == "event_msg"
        && record["payload"]["type"] == "thread_settings_applied"
        && record["payload"]["thread_id"].as_str() == Some(thread_id)
}

impl RolloutIdentity {
    // 首条元数据确定文件归属；分叉历史随后可以包含已声明的父会话和祖先。
    pub(crate) fn observe(&mut self, record: &Value, thread_id: &str) -> Result<bool> {
        if record["type"] != "session_meta" {
            self.require_owner()?;
            if own_settings(record, thread_id) {
                self.current_session = true;
            }
            return Ok(false);
        }
        let payload = &record["payload"];
        let id = payload["id"].as_str().context("无法确认会话记录标识")?;
        if id != thread_id && (!self.seen || !self.ancestors.contains(id)) {
            bail!("会话记录标识不匹配");
        }
        let first = !self.seen;
        self.seen = true;
        for parent in [
            payload.get("forked_from_id"),
            payload.pointer("/source/subagent/thread_spawn/parent_thread_id"),
        ]
        .into_iter()
        .flatten()
        .filter(|value| !value.is_null())
        {
            let parent = parent.as_str().context("无效的父会话标识")?;
            validate_thread_id(parent)?;
            if parent != thread_id {
                self.ancestors.insert(parent.to_owned());
            }
        }
        // 继承回合的时间会被重写，只有明确属于本会话的元数据或设置事件能结束继承段。
        self.current_session =
            id == thread_id && (!first || payload.get("forked_from_id").is_none_or(Value::is_null));
        Ok(first)
    }

    fn owns_turn(&self, record: &Value, thread_id: &str) -> bool {
        match record["payload"].get("thread_id") {
            Some(id) => id.as_str() == Some(thread_id),
            None => self.current_session,
        }
    }

    fn require_owner(&self) -> Result<()> {
        if !self.seen {
            bail!("无法确认会话记录标识");
        }
        Ok(())
    }
}

// 压缩后的 turn_context 可能已记录失败的目标模型，只按压缩时的设置确认来源。
pub(crate) fn native_compaction_source(home: &Path, thread_id: &str) -> Result<Option<String>> {
    let session = SessionModelReader::open(home, thread_id)?;
    let home = &session.home;
    let rollout = match session.index.rollout.clone() {
        Some(path) if path.try_exists()? => path,
        _ => match crate::message_delete::find_rollout_file_by_session_id(home, thread_id)? {
            Some(path) => path,
            None => return Ok(None),
        },
    };
    let mut identity = RolloutIdentity::default();
    let mut source = None;
    let mut native_history = false;
    let mut scoped_route = None;
    let mut applied_openai_model = None;
    let mut reader = BufReader::with_capacity(
        ROLLOUT_READ_BUFFER_BYTES,
        File::open(checked_path(home, &rollout)?)?,
    );
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let Some(record) = metadata_record(&line, "compacted") else {
            identity.require_owner()?;
            continue;
        };
        let first = identity.observe(&record, thread_id)?;
        let payload = &record["payload"];
        // 只有绑定账号的原生对话才能用创建账号补全线路，不能用当前默认账号推断密文来源。
        if first
            && payload["account_scoped"] == true
            && payload["model_provider"] == "openai"
            && payload["creator_account_id"].as_str() == session.index.creator_account_id.as_deref()
        {
            scoped_route = session.native_route_provider_id();
        }
        if own_settings(&record, thread_id) {
            let settings = &payload["thread_settings"];
            applied_openai_model = settings["model"]
                .as_str()
                .filter(|_| settings["model_provider_id"] == "openai")
                .map(str::to_owned);
        }
        if let Some("compacted") = record["type"].as_str() {
            source = None;
            let has_native = payload["replacement_history"]
                .as_array()
                .is_some_and(|items| {
                    items.iter().any(|item| {
                        item["type"] == "compaction"
                            && item["encrypted_content"].as_str().is_some_and(|value| {
                                !value.is_empty() && !value.starts_with("codey-summary-v1:")
                            })
                    })
                });
            native_history = has_native;
            if has_native {
                source = payload["resume_metadata"]["previous_turn_settings"]["model"]
                    .as_str()
                    .filter(|model| !model.trim().is_empty())
                    .and_then(|model| {
                        if crate::model_id::parse_alias(model).is_some() {
                            return Some(model.to_owned());
                        }
                        if !identity.current_session
                            || applied_openai_model.as_deref() != Some(model)
                        {
                            return None;
                        }
                        scoped_route
                            .as_deref()
                            .map(|route| crate::model_id::model_alias(route, model))
                    });
            }
        }
    }
    identity.require_owner()?;
    if native_history && source.is_none() {
        bail!("压缩历史缺少明确的源线路模型，请恢复原线路后重试");
    }
    Ok(source)
}

#[derive(Deserialize)]
struct MetadataPayload {
    model: Option<String>,
    #[serde(alias = "model_provider_id")]
    model_provider: Option<String>,
    #[serde(
        default,
        alias = "reasoning_effort",
        deserialize_with = "present_value"
    )]
    effort: Option<Value>,
    collaboration_mode: Option<Value>,
}

#[cfg(test)]
#[path = "session_model/latency_bench.rs"]
mod latency_bench;

#[cfg(test)]
mod tests {
    use super::*;

    fn remember_settings(
        home: &Path,
        thread_id: &str,
        model: &str,
        provider: Option<&str>,
        timestamp: Option<i64>,
    ) -> Result<()> {
        super::remember_settings(home, thread_id, model, provider, timestamp, None)
    }

    fn rollout_home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('saved',NULL,NULL,'session.jsonl');",
        )
        .unwrap();
        home
    }

    fn write_rollout(home: &Path, records: &[Value]) {
        std::fs::write(
            home.join("session.jsonl"),
            records
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
    }

    fn inherited_metadata() -> Vec<Value> {
        vec![
            json!({"type":"session_meta","payload":{
                "id":"saved","model_provider":"child-provider","forked_from_id":"parent"
            }}),
            json!({"type":"session_meta","payload":{
                "id":"parent","model_provider":"parent-provider",
                "source":{"subagent":{"thread_spawn":{"parent_thread_id":"ancestor"}}}
            }}),
            json!({"type":"session_meta","payload":{
                "id":"ancestor","model_provider":"ancestor-provider"
            }}),
        ]
    }

    #[test]
    fn metadata_headers_preserve_escaped_types_and_last_duplicate_fields() {
        let home = rollout_home();
        let mut records = vec![
            r#"{"type":"session_meta","payload":{"id":"saved","model_provider":"initial"}}"#,
            r#"{"type":"response_item","payload":{"text":"\"type\":\"session_meta\",\"id\":\"other\""}}"#,
            r#"{"type":"ignored","ty\u0070e":"turn\u005fcontext","payload":{},"payload":{"model":"route/escaped","effort":"low"}}"#,
        ];
        std::fs::write(home.path().join("session.jsonl"), records.join("\r\n")).unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({"status":"ok","threadId":"saved","model":"route/escaped",
                "modelProvider":"initial","reasoningEffort":"low"})
        );
        records.push(r#"{"type":"event_msg","payload":{"type":"ignored","type":"thread_settings_applied","thread_id":"saved","thread_settings":{"model":"route/applied","model_provider_id":"actual","reasoning_effort":null}}}"#);
        std::fs::write(home.path().join("session.jsonl"), records.join("\n")).unwrap();
        let applied = json!({"status":"ok","threadId":"saved","model":"route/applied",
            "modelProvider":"actual","reasoningEffort":null});
        assert_eq!(read(home.path(), "saved").unwrap(), applied);
        records.push(r#"{"type":"comp\u0061cted","payload":{"replacement_history":[{"type":"compaction","encrypted_content":"opaque"}],"resume_metadata":{"previous_turn_settings":{"model":"source/model"}}}}"#);
        std::fs::write(home.path().join("session.jsonl"), records.join("\n")).unwrap();
        assert_eq!(read(home.path(), "saved").unwrap(), applied);
        assert_eq!(
            native_compaction_source(home.path(), "saved")
                .unwrap()
                .as_deref(),
            Some("source/model")
        );
    }

    #[test]
    fn inherited_models_wait_for_settings_explicitly_applied_to_current_thread() {
        let home = rollout_home();
        let mut records = inherited_metadata();
        records.extend([
            json!({"type":"event_msg","payload":{"type":"thread_settings_applied",
                "thread_id":"parent","thread_settings":{
                    "model":"parent/model","model_provider_id":"parent-applied","reasoning_effort":"low"
                }
            }}),
            json!({"type":"turn_context","payload":{"model":"parent/latest","effort":"medium"}}),
        ]);
        write_rollout(home.path(), &records);
        assert_eq!(read(home.path(), "saved").unwrap()["status"], "missing");

        records.push(json!({"type":"event_msg","payload":{"type":"thread_settings_applied",
            "thread_id":"saved","thread_settings":{
                "model":"child/selected","model_provider_id":"child-applied","reasoning_effort":"high"
            }
        }}));
        write_rollout(home.path(), &records);
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({
                "status":"ok","threadId":"saved","model":"child/selected",
                "modelProvider":"child-applied","reasoningEffort":"high"
            })
        );

        // 原生子代理在设置事件后直接写入自己的回合，不会再写一条 session_meta。
        records.push(
            json!({"type":"turn_context","payload":{"model":"child/first-turn","effort":"max"}}),
        );
        write_rollout(home.path(), &records);
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({
                "status":"ok","threadId":"saved","model":"child/first-turn",
                "modelProvider":"child-applied","reasoningEffort":"max"
            })
        );

        records.extend([
            json!({"type":"session_meta","payload":{"id":"saved","model_provider":"stale-provider"}}),
            json!({"type":"turn_context","payload":{"model":"child/latest","effort":null}}),
        ]);
        write_rollout(home.path(), &records);
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({
                "status":"ok","threadId":"saved","model":"child/latest",
                "modelProvider":"child-applied","reasoningEffort":null
            })
        );
    }

    #[test]
    fn repeated_owner_metadata_and_explicit_turn_identity_preserve_child_provider() {
        let home = rollout_home();
        for own_record in [
            json!({"type":"session_meta","payload":{"id":"saved","model_provider":"ignored-provider"}}),
            json!({"type":"turn_context","payload":{"thread_id":"saved","model":"child/model"}}),
        ] {
            let mut records = inherited_metadata();
            records.push(json!({"type":"turn_context","payload":{"model":"ancestor/model"}}));
            records.push(own_record.clone());
            if own_record["type"] == "session_meta" {
                records.push(json!({"type":"turn_context","payload":{"model":"child/model"}}));
            }
            records.push(json!({"type":"turn_context","payload":{"thread_id":"parent","model":"parent/model"}}));
            write_rollout(home.path(), &records);
            assert_eq!(
                read(home.path(), "saved").unwrap(),
                json!({
                    "status":"ok","threadId":"saved","model":"child/model","modelProvider":"child-provider"
                })
            );
        }
        // 只有来源关系、没有分叉历史的子会话可以直接读取自己的回合。
        write_rollout(
            home.path(),
            &[
                json!({"type":"session_meta","payload":{
                    "id":"saved","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent"}}}
                }}),
                json!({"type":"turn_context","payload":{"model":"child/model"}}),
            ],
        );
        assert_eq!(read(home.path(), "saved").unwrap()["model"], "child/model");
    }

    #[test]
    fn inherited_only_history_uses_current_thread_fallbacks_without_parent_effort() {
        let home = rollout_home();
        let mut records = inherited_metadata();
        records.push(json!({"type":"turn_context","timestamp":"2026-01-03T00:00:00Z",
            "payload":{"model":"parent/model","model_provider":"parent-provider","effort":"high"}
        }));
        write_rollout(home.path(), &records);
        assert_eq!(read(home.path(), "saved").unwrap()["status"], "missing");
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute(
            "UPDATE threads SET model='child/database',model_provider='child-database'",
            [],
        )
        .unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({
                "status":"ok","threadId":"saved","model":"child/database",
                "modelProvider":"child-database","indexedModelProvider":"child-database"
            })
        );
        remember_settings(
            home.path(),
            "saved",
            "child/confirmed",
            Some("child-confirmed"),
            None,
        )
        .unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({
                "status":"ok","threadId":"saved","model":"child/confirmed",
                "modelProvider":"child-confirmed","indexedModelProvider":"child-database"
            })
        );
    }

    #[test]
    fn applied_settings_respect_confirmed_time_and_effort_presence() {
        let home = rollout_home();
        let confirmed_at = crate::chrono::DateTime::parse_from_rfc3339("2026-01-02T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        remember_settings(
            home.path(),
            "saved",
            "child/confirmed",
            None,
            Some(confirmed_at),
        )
        .unwrap();
        for (timestamp, effort, expected_model) in [
            (
                Some("2026-01-03T00:00:00Z"),
                Some(Value::Null),
                "child/applied",
            ),
            (Some("2026-01-03T00:00:00Z"), None, "child/applied"),
            (
                Some("2026-01-01T00:00:00Z"),
                Some(json!("high")),
                "child/confirmed",
            ),
            (None, Some(json!("high")), "child/confirmed"),
        ] {
            let mut records = inherited_metadata();
            let mut settings = json!({"type":"event_msg","timestamp":timestamp,"payload":{
                "type":"thread_settings_applied","thread_id":"saved","thread_settings":{"model":"child/applied"}
            }});
            if let Some(effort) = effort.clone() {
                settings["payload"]["thread_settings"]["reasoning_effort"] = effort;
            }
            records.push(settings);
            write_rollout(home.path(), &records);
            let result = read(home.path(), "saved").unwrap();
            assert_eq!(result["model"], expected_model);
            assert_eq!(
                result.get("reasoningEffort").cloned(),
                if expected_model == "child/applied" {
                    effort
                } else {
                    None
                }
            );
        }
    }

    #[test]
    fn both_readers_reject_wrong_or_missing_initial_identity_and_undeclared_ancestors() {
        let home = rollout_home();
        remember_settings(home.path(), "saved", "child/confirmed", None, None).unwrap();
        let owner = json!({"type":"session_meta","payload":{"id":"saved"}});
        let turn = json!({"type":"turn_context","payload":{"model":"child/model"}});
        for first in [
            json!({"type":"session_meta","payload":{"id":"other"}}),
            json!({"type":"session_meta","payload":{}}),
            json!({"type":"session_meta","payload":{"id":7}}),
            turn.clone(),
        ] {
            write_rollout(home.path(), &[first, owner.clone(), turn.clone()]);
            assert!(read(home.path(), "saved").is_err());
            assert!(native_compaction_source(home.path(), "saved").is_err());
        }
        for prefix in ["not-json", ""] {
            std::fs::write(
                home.path().join("session.jsonl"),
                format!("{prefix}\n{owner}\n{turn}"),
            )
            .unwrap();
            assert!(read(home.path(), "saved").is_err());
            assert!(native_compaction_source(home.path(), "saved").is_err());
        }
        for records in [
            vec![
                owner.clone(),
                turn.clone(),
                json!({"type":"session_meta","payload":{"id":"other"}}),
            ],
            vec![turn],
            vec![
                owner.clone(),
                json!({"type":"session_meta","payload":{"id":"other"}}),
            ],
            vec![
                inherited_metadata()[0].clone(),
                json!({"type":"session_meta","payload":{"id":"ancestor"}}),
            ],
            vec![owner, json!({"type":"session_meta","payload":{"id":null}})],
        ] {
            write_rollout(home.path(), &records);
            assert!(read(home.path(), "saved").is_err());
            assert!(native_compaction_source(home.path(), "saved").is_err());
        }
    }

    #[test]
    fn inherited_native_compaction_keeps_its_explicit_source_until_replaced() {
        let home = rollout_home();
        let mut records = inherited_metadata();
        records.extend([
            json!({"type":"compacted","payload":{
                "replacement_history":[{"type":"compaction","encrypted_content":"opaque"}],
                "resume_metadata":{"previous_turn_settings":{"model":"ancestor/source"}}
            }}),
            json!({"type":"turn_context","payload":{"model":"parent/model"}}),
        ]);
        write_rollout(home.path(), &records);
        assert_eq!(
            native_compaction_source(home.path(), "saved")
                .unwrap()
                .as_deref(),
            Some("ancestor/source")
        );
        assert_eq!(read(home.path(), "saved").unwrap()["status"], "missing");
        records.push(json!({"type":"compacted","payload":{"replacement_history":[
            {"type":"compaction","encrypted_content":"codey-summary-v1:portable"}
        ]}}));
        write_rollout(home.path(), &records);
        assert_eq!(
            native_compaction_source(home.path(), "saved").unwrap(),
            None
        );
    }

    #[test]
    fn reasoning_effort_tracks_the_selected_record_and_preserves_legacy_absence() {
        let home = tempfile::tempdir().unwrap();
        remember_settings(home.path(), "saved", "legacy", None, None).unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap()
                .get("reasoningEffort")
                .is_none()
        );
        for effort in [json!("high"), Value::Null] {
            super::remember_settings(home.path(), "saved", "selected", None, None, Some(&effort))
                .unwrap();
            assert_eq!(
                read(home.path(), "saved").unwrap()["reasoningEffort"],
                effort
            );
        }
        for effort in [json!("invalid"), json!(3), json!({}), json!(" high ")] {
            assert!(
                super::remember_settings(
                    home.path(),
                    "saved",
                    "selected",
                    None,
                    None,
                    Some(&effort)
                )
                .is_err()
            );
        }
        remember_settings(home.path(), "saved", "different-model", None, None).unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap()
                .get("reasoningEffort")
                .is_none()
        );
    }

    #[test]
    fn history_effort_comes_from_same_turn_and_top_level_null_wins() {
        let home = tempfile::tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT, rollout_path TEXT); INSERT INTO threads VALUES ('saved','session.jsonl');").unwrap();
        for (payload, expected) in [
            (
                json!({"model":"latest","effort":"high"}),
                Some(json!("high")),
            ),
            (json!({"model":"latest"}), None),
            (
                json!({"model":"latest","effort":null,"collaboration_mode":{"settings":{"reasoning_effort":"low"}}}),
                Some(Value::Null),
            ),
            (
                json!({"model":"latest","collaboration_mode":{"settings":{"reasoning_effort":"low"}}}),
                Some(json!("low")),
            ),
            (json!({"model":"latest","effort":"invalid"}), None),
        ] {
            std::fs::write(
                home.path().join("session.jsonl"),
                format!(
                    "{}\n{}\n{}\n",
                    json!({"type":"session_meta","payload":{"id":"saved"}}),
                    json!({"type":"turn_context","payload":{"model":"old","effort":"medium"}}),
                    json!({"type":"turn_context","payload":payload})
                ),
            )
            .unwrap();
            let saved = read(home.path(), "saved").unwrap();
            assert_eq!(saved["model"], "latest");
            assert_eq!(saved.get("reasoningEffort").cloned(), expected);
        }
    }

    #[test]
    fn legacy_confirmation_inherits_effort_only_for_same_model() {
        let home = tempfile::tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT, rollout_path TEXT); INSERT INTO threads VALUES ('saved','session.jsonl');").unwrap();
        std::fs::write(home.path().join("session.jsonl"), format!("{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"saved"}}),
            json!({"type":"turn_context","timestamp":"2026-01-01T00:00:00Z","payload":{"model":"same","effort":"high"}}))).unwrap();
        remember_settings(home.path(), "saved", "same", None, None).unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap()["reasoningEffort"],
            "high"
        );
        super::remember_settings(home.path(), "saved", "same", None, None, Some(&Value::Null))
            .unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap().get("reasoningEffort"),
            Some(&Value::Null)
        );
        remember_settings(home.path(), "saved", "different", None, None).unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap()
                .get("reasoningEffort")
                .is_none()
        );
    }

    fn model_history(home: &Path, timestamp: Option<&str>, model: &str) {
        let path = home.join("session.jsonl");
        std::fs::write(path, format!("{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":"saved","model_provider":"session-provider"}}),
            json!({"type":"turn_context","timestamp":timestamp,"payload":{"model":model,"model_provider":"turn-provider"}}),
        )).unwrap();
    }

    #[test]
    fn confirmed_unsent_selection_survives_reopening_and_is_isolated() {
        let home = tempfile::tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('saved','default','session.jsonl');
            INSERT INTO threads VALUES ('other','other-model',NULL);",
        )
        .unwrap();
        model_history(home.path(), Some("2026-01-01T00:00:00Z"), "old-model");
        let selected = crate::chrono::DateTime::parse_from_rfc3339("2026-01-02T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        remember_settings(
            home.path(),
            "saved",
            " route/new ",
            Some(" codey_router "),
            Some(selected),
        )
        .unwrap();
        let expected = json!({"status":"ok","threadId":"saved","model":"route/new","modelProvider":"codey_router"});
        assert_eq!(read(home.path(), "saved").unwrap(), expected);
        drop(db);
        // 没有进程内缓存，重新读取磁盘仍得到已经确认但尚未用于新回合的选择。
        assert_eq!(read(home.path(), "saved").unwrap(), expected);
        assert_eq!(read(home.path(), "other").unwrap()["model"], "other-model");
        assert_eq!(read(home.path(), "new").unwrap()["status"], "missing");
        remember_settings(home.path(), "saved", "outdated", None, Some(selected - 1)).unwrap();
        assert_eq!(read(home.path(), "saved").unwrap(), expected);
        model_history(home.path(), Some("2026-01-03T00:00:00Z"), "external-model");
        assert_eq!(
            read(home.path(), "saved").unwrap()["model"],
            "external-model"
        );
        assert_eq!(
            read(home.path(), "saved").unwrap()["modelProvider"],
            "turn-provider"
        );
        for timestamp in [None, Some("not-a-date"), Some("2026-01-02T00:00:00Z")] {
            model_history(home.path(), timestamp, "legacy-model");
            assert_eq!(read(home.path(), "saved").unwrap(), expected);
        }
    }

    #[test]
    fn confirmation_without_history_uses_receive_time_for_invalid_timestamp() {
        let home = tempfile::tempdir().unwrap();
        for (id, time) in [
            ("absent", None),
            ("negative", Some(-1)),
            ("future", Some(i64::MAX)),
        ] {
            let before = crate::chrono::Utc::now().timestamp_millis();
            remember_settings(home.path(), id, "route/model", None, time).unwrap();
            let after = crate::chrono::Utc::now().timestamp_millis();
            let record = confirmed_model(&home.path().canonicalize().unwrap(), id)
                .unwrap()
                .unwrap();
            assert!((before..=after).contains(&record.selected_at_ms));
            assert_eq!(read(home.path(), id).unwrap()["model"], "route/model");
        }
    }

    #[test]
    fn confirmed_selection_does_not_bypass_rollout_identity_errors() {
        let home = tempfile::tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('saved','session.jsonl');",
        )
        .unwrap();
        remember_settings(home.path(), "saved", "route/model", None, None).unwrap();
        for body in [
            "invalid",
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"other\"}}",
        ] {
            std::fs::write(home.path().join("session.jsonl"), body).unwrap();
            assert!(read(home.path(), "saved").is_err());
        }
    }

    #[test]
    fn confirmed_model_preserves_catalog_names_with_internal_spaces() {
        let home = tempfile::tempdir().unwrap();
        remember_settings(home.path(), "saved", " route/model name ", None, None).unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap()["model"],
            "route/model name"
        );
    }

    #[test]
    fn rejects_invalid_confirmation_and_store_without_mutation() {
        let home = tempfile::tempdir().unwrap();
        for id in ["", "../saved", "with/slash"] {
            assert!(remember_settings(home.path(), id, "model", None, None).is_err());
        }
        for model in ["", "  ", "with\nnewline", "with\0null"] {
            assert!(remember_settings(home.path(), "saved", model, None, None).is_err());
        }
        assert!(remember_settings(home.path(), "saved", "model", Some(" "), None).is_err());
        let store = home.path().join("codey-session-models");
        assert!(!store.exists());
        std::fs::create_dir(&store).unwrap();
        let path = store.join("saved.json");
        for content in [
            "invalid".to_owned(),
            json!({"thread_id":"other","model":"model","provider":null,"selected_at_ms":1})
                .to_string(),
            json!({"thread_id":"saved","model":"model","provider":null,"selected_at_ms":0})
                .to_string(),
        ] {
            std::fs::write(&path, &content).unwrap();
            assert!(read(home.path(), "saved").is_err());
            assert!(remember_settings(home.path(), "saved", "new", None, None).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
            assert_eq!(std::fs::read_dir(&store).unwrap().count(), 1);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_store_escape_and_uses_private_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let store = home.path().join("codey-session-models");
        symlink(outside.path(), &store).unwrap();
        assert!(remember_settings(home.path(), "saved", "model", None, None).is_err());
        assert!(read(home.path(), "saved").is_err());
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        std::fs::remove_file(&store).unwrap();
        remember_settings(home.path(), "saved", "model", None, None).unwrap();
        assert_eq!(
            std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(store.join("saved.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let bytes = std::fs::read(store.join("saved.json")).unwrap();
        symlink(store.join("saved.json"), store.join("other.json")).unwrap();
        assert!(remember_settings(home.path(), "other", "new", None, None).is_err());
        assert!(read(home.path(), "other").is_err());
        assert_eq!(std::fs::read(store.join("saved.json")).unwrap(), bytes);
    }

    #[test]
    fn concurrent_notifications_keep_latest_selection() {
        let home = tempfile::tempdir().unwrap();
        let start = std::sync::Barrier::new(12);
        std::thread::scope(|scope| {
            for timestamp in 1..=12 {
                let home = home.path();
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    super::remember_settings(
                        home,
                        "saved",
                        &format!("model-{timestamp}"),
                        Some(&format!("provider-{timestamp}")),
                        Some(timestamp),
                        Some(&json!(if timestamp == 12 { "high" } else { "low" })),
                    )
                    .unwrap()
                });
            }
        });
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({"status":"ok", "threadId":"saved", "model":"model-12",
                "modelProvider":"provider-12", "reasoningEffort":"high"})
        );
    }

    #[test]
    fn queued_notifications_wait_for_local_writer_before_file_lock_timeout() {
        use std::sync::mpsc;
        use std::time::Duration;

        let home = tempfile::tempdir().unwrap();
        remember_settings(home.path(), "saved", "initial", None, Some(1)).unwrap();
        let store = home
            .path()
            .canonicalize()
            .unwrap()
            .join("codey-session-models");
        let lock_path = store.join("saved.lock");
        let local_lock = settings_write_lock(&lock_path).unwrap();
        let local_guard = local_lock.lock().unwrap();
        // 其他会话不等待本会话，重复查询仍取得同一把进程内锁。
        let same_lock = settings_write_lock(&lock_path).unwrap();
        assert!(same_lock.try_lock().is_err());
        let other_lock = settings_write_lock(&store.join("other.lock")).unwrap();
        let _other_guard = other_lock.try_lock().unwrap();
        let file_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        file_lock.lock().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (completed_tx, completed_rx) = mpsc::channel();

        std::thread::scope(|scope| {
            for timestamp in [3, 2] {
                let home = home.path();
                let started_tx = started_tx.clone();
                let completed_tx = completed_tx.clone();
                scope.spawn(move || {
                    started_tx.send(()).unwrap();
                    completed_tx
                        .send(remember_settings_with_lock_timeout(
                            home,
                            "saved",
                            &format!("model-{timestamp}"),
                            None,
                            Some(timestamp),
                            None,
                            Duration::from_millis(50),
                        ))
                        .unwrap();
                });
            }
            for _ in 0..2 {
                started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            }
            // 模拟本进程的慢写入超过文件锁额度，排队通知应继续等待。
            let premature = completed_rx.recv_timeout(Duration::from_millis(150));
            file_lock.unlock().unwrap();
            drop(local_guard);
            assert!(matches!(premature, Err(mpsc::RecvTimeoutError::Timeout)));
            for _ in 0..2 {
                completed_rx
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap()
                    .unwrap();
            }
        });
        assert_eq!(read(home.path(), "saved").unwrap()["model"], "model-3");
    }

    #[test]
    fn native_compaction_requires_matching_account_and_settings_for_bare_models() {
        let home = tempfile::tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT, rollout_path TEXT, model_provider TEXT, creator_account_id TEXT);
            INSERT INTO threads VALUES ('saved','session.jsonl','openai','original');").unwrap();
        let owner = json!({"type":"session_meta","payload":{"id":"saved", "model_provider":"openai",
            "account_scoped":true,"creator_account_id":"original"}});
        let settings = json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"saved",
            "thread_settings":{"model_provider_id":"openai","model":"shared"}}});
        let compacted = json!({"type":"compacted","payload":{
            "replacement_history":[{"type":"compaction","encrypted_content":"opaque"}],
            "resume_metadata":{"previous_turn_settings":{"model":"shared"}}
        }});
        let records = [
            owner,
            settings,
            compacted,
            json!({"type":"turn_context","payload":{"model":"target/new"}}),
        ];
        write_rollout(home.path(), &records);
        assert_eq!(
            native_compaction_source(home.path(), "saved")
                .unwrap()
                .as_deref(),
            Some("codey-official-account-original/shared")
        );
        for (index, key, value) in [
            (0, "/payload/account_scoped", json!(false)),
            (0, "/payload/creator_account_id", json!("different")),
            (1, "/payload/thread_id", json!("parent")),
            (1, "/payload/thread_settings/model", json!("different")),
            (
                1,
                "/payload/thread_settings/model_provider_id",
                json!("codey_router"),
            ),
        ] {
            let mut changed = records.clone();
            *changed[index].pointer_mut(key).unwrap() = value;
            write_rollout(home.path(), &changed);
            assert!(
                native_compaction_source(home.path(), "saved").is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn native_compaction_source_uses_compacted_origin_and_expires_after_portable_summary() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("session.jsonl");
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, rollout_path TEXT, model TEXT);
            INSERT INTO threads VALUES ('saved','session.jsonl','target/new');",
        )
        .unwrap();
        let identity =
            json!({"type":"session_meta","payload":{"id":"saved","model_provider":"codey_router"}});
        let native = json!({"type":"compacted","payload":{
            "replacement_history":[{"type":"compaction","encrypted_content":"opaque"}],
            "resume_metadata":{"previous_turn_settings":{"model":"source/old"}}
        }});
        let target = json!({"type":"turn_context","payload":{"model":"target/new"}});
        let write = |records: &[Value]| {
            std::fs::write(
                &path,
                records
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap()
        };
        write(&[identity.clone(), native.clone(), target.clone()]);
        assert_eq!(
            native_compaction_source(home.path(), "saved")
                .unwrap()
                .as_deref(),
            Some("source/old")
        );
        assert_eq!(read(home.path(), "saved").unwrap()["model"], "target/new");
        // 旧会话的创建时 provider 不随恢复更新；压缩来源以该记录自身的模型为准。
        let original_provider =
            json!({"type":"session_meta","payload":{"id":"saved","model_provider":"openai"}});
        write(&[original_provider.clone(), target.clone()]);
        assert_eq!(
            native_compaction_source(home.path(), "saved").unwrap(),
            None
        );
        write(&[original_provider, native.clone(), target.clone()]);
        assert_eq!(
            native_compaction_source(home.path(), "saved")
                .unwrap()
                .as_deref(),
            Some("source/old")
        );
        let portable = json!({"type":"compacted","payload":{"replacement_history":[
            {"type":"compaction","encrypted_content":"codey-summary-v1:portable"}
        ]}});
        write(&[identity.clone(), native.clone(), target, portable]);
        assert_eq!(
            native_compaction_source(home.path(), "saved").unwrap(),
            None
        );
        let mut unknown = native.clone();
        unknown["payload"]["resume_metadata"]["previous_turn_settings"]["model"] =
            json!("raw-model");
        write(&[identity.clone(), unknown]);
        assert!(native_compaction_source(home.path(), "saved").is_err());
        write(&[
            json!({"type":"session_meta","payload":{"id":"other","model_provider":"codey_router"}}),
            native,
        ]);
        assert!(native_compaction_source(home.path(), "saved").is_err());
        let outside = tempfile::NamedTempFile::new().unwrap();
        db.execute(
            "UPDATE threads SET rollout_path=?1",
            [outside.path().to_str().unwrap()],
        )
        .unwrap();
        assert!(
            native_compaction_source(home.path(), "saved")
                .unwrap_err()
                .to_string()
                .contains("不在")
        );
    }

    #[test]
    fn latest_valid_rollout_model_takes_priority_over_database_default() {
        let home = tempfile::tempdir().unwrap();
        let db_path = home.path().join("state_5.sqlite");
        let db = Connection::open(&db_path).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
             INSERT INTO threads VALUES ('saved', 'default', 'database-provider', 'session.jsonl');",
        )
        .unwrap();
        let path = home.path().join("session.jsonl");
        let records = [
            json!({"type":"session_meta","payload":{"id":"saved","model_provider":"session-provider"}}),
            json!({"type":"turn_context","payload":{"model":"old","model_provider":"old-provider"}}),
            json!({"type":"turn_context","payload":{"model":"latest","model_provider":"latest-provider"}}),
            json!({"type":"turn_context","payload":{"model":"  ","model_provider":"ignored-provider"}}),
            json!({"type":"turn_context","payload":{"model_provider":"also-ignored"}}),
        ];
        let content = records
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&path, &content).unwrap();
        let db_before = std::fs::read(&db_path).unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({"status":"ok","threadId":"saved","model":"latest",
                "modelProvider":"latest-provider","indexedModelProvider":"database-provider"})
        );
        assert_eq!(std::fs::read(&db_path).unwrap(), db_before);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);

        // 无 provider 的新回合不继承上一模型或数据库模型的 provider。
        std::fs::write(
            &path,
            format!(
                "{content}\n{}",
                json!({"type":"turn_context","payload":{"model":"newest"}})
            ),
        )
        .unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({"status":"ok","threadId":"saved","model":"newest",
                "modelProvider":"session-provider","indexedModelProvider":"database-provider"})
        );
    }

    #[test]
    fn database_model_is_fallback_only_for_missing_rollout_or_model() {
        let home = tempfile::tempdir().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
             INSERT INTO threads VALUES ('saved', 'default', 'database-provider', 'session.jsonl');",
        ).unwrap();
        let expected = json!({"status":"ok","threadId":"saved","model":"default",
            "modelProvider":"database-provider","indexedModelProvider":"database-provider"});
        assert_eq!(read(home.path(), "saved").unwrap(), expected);
        let path = home.path().join("session.jsonl");
        std::fs::write(&path, json!({"type":"session_meta","payload":{"id":"saved","model_provider":"other-provider"}}).to_string()).unwrap();
        assert_eq!(read(home.path(), "saved").unwrap(), expected);

        std::fs::write(
            &path,
            json!({"type":"session_meta","payload":{"id":"other"}}).to_string(),
        )
        .unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap_err()
                .to_string()
                .contains("不匹配")
        );
        std::fs::write(&path, "invalid metadata").unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap_err()
                .to_string()
                .contains("无法确认")
        );
        std::fs::write(&path, [0xff]).unwrap();
        assert!(read(home.path(), "saved").is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(read(home.path(), "saved").is_err());
        let outside = tempfile::NamedTempFile::new().unwrap();
        db.execute(
            "UPDATE threads SET rollout_path=?1",
            [outside.path().to_str().unwrap()],
        )
        .unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap_err()
                .to_string()
                .contains("不在")
        );
    }

    #[test]
    fn missing_model_is_distinct_from_corrupt_metadata() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            read(home.path(), "empty").unwrap(),
            json!({"status":"missing", "threadId":"empty"})
        );
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT, rollout_path TEXT); INSERT INTO threads VALUES ('legacy','session.jsonl');").unwrap();
        std::fs::write(
            home.path().join("session.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"legacy\"}}\n",
        )
        .unwrap();
        assert_eq!(read(home.path(), "legacy").unwrap()["status"], "missing");
        drop(db);
        std::fs::write(home.path().join("state_5.sqlite"), "invalid sqlite").unwrap();
        assert!(read(home.path(), "legacy").is_err());
    }

    #[test]
    fn reads_saved_model_without_modifying_database_or_returning_body() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("state_5.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, body TEXT);
            INSERT INTO threads VALUES ('saved', 'account/astra', 'codey_router', 'private conversation');").unwrap();
        drop(db);
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({
                "status":"ok", "threadId":"saved", "model":"account/astra",
                "modelProvider":"codey_router", "indexedModelProvider":"codey_router"
            })
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!home.path().join("state_5.sqlite-wal").exists());
    }

    #[test]
    fn falls_back_to_last_turn_metadata_for_legacy_catalogs() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("session.jsonl");
        std::fs::write(&path, concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"saved\",\"model_provider\":\"codey_router\"}}\n",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"account/old\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"content\":\"private conversation\"}}\n",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"account/astra\"}}\n"
        )).unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('saved', 'session.jsonl');",
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap()["model"],
            "account/astra"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(read(home.path(), "../saved").is_err());
        assert_eq!(read(home.path(), "missing").unwrap()["status"], "missing");
    }

    #[test]
    fn rejects_outside_rollouts_and_mismatched_identity() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE threads (id TEXT, rollout_path TEXT);")
            .unwrap();
        db.execute(
            "INSERT INTO threads VALUES ('saved', ?1)",
            [outside.path().to_str().unwrap()],
        )
        .unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap_err()
                .to_string()
                .contains("不在")
        );
        std::fs::write(
            home.path().join("session.jsonl"),
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"different\"}}\n",
        )
        .unwrap();
        db.execute("UPDATE threads SET rollout_path='session.jsonl'", [])
            .unwrap();
        assert!(
            read(home.path(), "saved")
                .unwrap_err()
                .to_string()
                .contains("不匹配")
        );
    }

    #[test]
    fn remembers_and_reads_persistent_reasoning_effort() {
        let home = tempfile::tempdir().unwrap();
        let persistent = json!("persistent");
        assert!(valid_reasoning_effort(&persistent));
        super::remember_settings(
            home.path(),
            "saved",
            "route/gpt-6.3-astra",
            Some("codey_router"),
            Some(1_700_000_000_000),
            Some(&persistent),
        )
        .unwrap();
        assert_eq!(
            read(home.path(), "saved").unwrap(),
            json!({
                "status": "ok",
                "threadId": "saved",
                "model": "route/gpt-6.3-astra",
                "modelProvider": "codey_router",
                "reasoningEffort": "persistent"
            })
        );
    }
}
