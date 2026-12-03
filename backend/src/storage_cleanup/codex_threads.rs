//! Codex 会话来源核对与数据库维护：判断哪些会话 ID 已不属于任何现存会话
//! （含 `state_*.sqlite` 中 rollout 缺失且无存活关联的僵尸会话与孤立子代理），
//! 并在受管 SQLite 数据库内分批删除派生/僵尸记录、回收空闲页与截断膨胀 WAL。

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::fs_util::{FileFingerprint, ensure_managed_non_symlink_path};
use crate::sqlite_util::table_columns;

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(3);
/// 每次增量回收的页数；分批提交，让 Codex 的写入可以穿插进行。
const VACUUM_PAGES_PER_STEP: i64 = 2048;
const MAX_VACUUM_STEPS: usize = 4096;
const DELETE_THREADS_PER_TRANSACTION: usize = 16;
const DELETE_STATE_THREADS_PER_TRANSACTION: usize = 32;
/// 新创建会话宽限时长：近 24 小时内在 state 库更新过的行一律视为现存。
const THREAD_RECENT_GRACE_SECS: i64 = 24 * 60 * 60;
/// 低于该大小的空闲页不单独列出或触发 VACUUM。
pub(super) const MIN_COMPACT_FREE_BYTES: u64 = 1024 * 1024;
/// 低于该大小的 WAL 文件不单独列为可截断空间。
const MIN_COMPACT_WAL_BYTES: u64 = 2 * 1024 * 1024;
pub(super) const THREAD_HISTORY_TABLES: [&str; 4] = [
    "thread_items",
    "thread_realtime_items",
    "thread_turns",
    "thread_history_projection_state",
];
const STATE_THREAD_CHILD_TABLES: [&str; 9] = [
    "thread_read_receipts",
    "session_model_ids",
    "guardian_review_feedback",
    "thread_dynamic_tools",
    "thread_attachments",
    "queued_items",
    "queued_thread_revisions",
    "thread_goals",
    "thread_turn_summaries",
];
const AUX_THREAD_TABLES: [&str; 4] = [
    "queued_items",
    "queued_thread_revisions",
    "thread_goals",
    "thread_turn_summaries",
];

pub(super) fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// 提取文件名中出现的所有 UUID（子代理 rollout 文件名同时带父、子会话 ID）。
pub(super) fn uuids_in(name: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes = name.as_bytes();
    let mut index = 0;
    while index + 36 <= bytes.len() {
        if let Some(candidate) = name.get(index..index + 36)
            && is_uuid(candidate)
        {
            found.push(candidate.to_ascii_lowercase());
            index += 36;
        } else {
            index += 1;
        }
    }
    found
}

pub(super) fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
    Ok(connection)
}

fn open_read_write(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(SQLITE_BUSY_TIMEOUT)?;
    Ok(connection)
}

fn is_database_file(name: &str) -> bool {
    name == ".codex-global-state.sqlite"
        || ((name.ends_with(".sqlite") || name.ends_with(".sqlite3") || name.ends_with(".db"))
            && !name.starts_with('.'))
}

/// Codex 数据目录根部与 `sqlite/` 子目录中的数据库文件。
pub(super) fn codex_database_files(codex_home: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in [codex_home.to_path_buf(), codex_home.join("sqlite")] {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_database_file(&name) && entry.file_type().is_ok_and(|kind| kind.is_file()) {
                files.push(entry.path());
            }
        }
    }
    files.sort();
    files
}

fn collect_column(
    connection: &Connection,
    table: &str,
    column: &str,
    out: &mut HashSet<String>,
) -> rusqlite::Result<()> {
    if !table_columns(connection, table)?.contains(column) {
        return Ok(());
    }
    let mut statement = connection.prepare(&format!("SELECT DISTINCT {column} FROM {table}"))?;
    let rows = statement.query_map([], |row| row.get::<_, Option<String>>(0))?;
    for row in rows {
        if let Some(id) = row? {
            out.insert(id.to_ascii_lowercase());
        }
    }
    Ok(())
}

fn add_edge(edges: &mut HashMap<String, Vec<String>>, a: &str, b: &str) {
    let a = a.to_ascii_lowercase();
    let b = b.to_ascii_lowercase();
    if a.is_empty() || b.is_empty() || a == b {
        return;
    }
    edges.entry(a.clone()).or_default().push(b.clone());
    edges.entry(b).or_default().push(a);
}

fn subagent_parent_id(source: &str) -> Option<String> {
    if !source.contains("parent_thread_id") {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(source)
        .ok()?
        .get("subagent")?
        .get("thread_spawn")?
        .get("parent_thread_id")?
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_ascii_lowercase)
}

fn load_external_live_ids(codex_home: &Path, dbs: &[PathBuf]) -> Result<HashSet<String>, String> {
    let mut ids = HashSet::new();
    for dir in ["sessions", "archived_sessions"] {
        let mut stack = vec![codex_home.join(dir)];
        while let Some(current) = stack.pop() {
            let entries = match fs::read_dir(&current) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!("无法读取会话目录 {}：{error}", current.display()));
                }
            };
            for entry in entries {
                let entry = entry.map_err(|error| format!("无法读取会话目录：{error}"))?;
                let kind = entry
                    .file_type()
                    .map_err(|error| format!("无法读取会话目录：{error}"))?;
                if kind.is_dir() {
                    stack.push(entry.path());
                } else {
                    ids.extend(uuids_in(&entry.file_name().to_string_lossy()));
                }
            }
        }
    }

    let index = codex_home.join("session_index.jsonl");
    match fs::read_to_string(&index) {
        Ok(text) => {
            for line in text.lines() {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(line)
                    && let Some(id) = value.get("id").and_then(serde_json::Value::as_str)
                {
                    ids.insert(id.to_ascii_lowercase());
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("无法读取会话索引：{error}")),
    }

    for db in dbs {
        let connection = open_read_only(db)
            .map_err(|error| format!("无法读取 {}：{error}", db.display()))?;
        collect_column(&connection, "local_thread_catalog", "thread_id", &mut ids)
            .map_err(|error| format!("无法读取 {} 中的桌面会话目录：{error}", db.display()))?;
    }
    Ok(ids)
}

/// 所有仍然存活的会话 ID：磁盘会话正文、会话索引、桌面端会话目录、
/// 有效的 Codex 会话表记录（含近 24 小时更新与无 `rollout_path` 列/空路径的记录）
/// 及其通过子代理关系关联的父子会话。
/// 任一来源读取失败都返回错误，调用方据此放弃判定，避免误把现存会话当成已删除。
pub(super) struct KnownThreads {
    ids: HashSet<String>,
}

impl KnownThreads {
    pub(super) fn load(codex_home: &Path) -> Result<Self, String> {
        let dbs = codex_database_files(codex_home);
        let external_live = load_external_live_ids(codex_home, &dbs)?;
        let mut live_ids = external_live.clone();
        let mut edges = HashMap::<String, Vec<String>>::new();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        for db in &dbs {
            let connection = open_read_only(db)
                .map_err(|error| format!("无法读取 {}：{error}", db.display()))?;
            let mut read = || -> rusqlite::Result<()> {
                let threads_cols = table_columns(&connection, "threads")?;
                let spawn_cols = table_columns(&connection, "thread_spawn_edges")?;
                let has_spawn_edges = spawn_cols.contains("parent_thread_id")
                    && spawn_cols.contains("child_thread_id");
                let has_rollout_path_schema =
                    threads_cols.contains("id") && threads_cols.contains("rollout_path");

                if has_spawn_edges {
                    let mut stmt = connection.prepare(
                        "SELECT parent_thread_id, child_thread_id FROM thread_spawn_edges",
                    )?;
                    let rows = stmt.query_map([], |row| {
                        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?))
                    })?;
                    for row in rows {
                        let (parent, child) = row?;
                        if let (Some(p), Some(c)) = (parent, child) {
                            add_edge(&mut edges, &p, &c);
                            if !has_rollout_path_schema {
                                live_ids.insert(p.to_ascii_lowercase());
                                live_ids.insert(c.to_ascii_lowercase());
                            }
                        }
                    }
                }

                if !threads_cols.contains("id") {
                    return Ok(());
                }
                if !has_rollout_path_schema {
                    collect_column(&connection, "threads", "id", &mut live_ids)?;
                    return Ok(());
                }

                let updated_at_expr = if threads_cols.contains("updated_at") {
                    "updated_at"
                } else {
                    "NULL"
                };
                let updated_at_ms_expr = if threads_cols.contains("updated_at_ms") {
                    "updated_at_ms"
                } else {
                    "NULL"
                };
                let source_expr = if threads_cols.contains("source") {
                    "source"
                } else {
                    "NULL"
                };
                let attached_parent_expr = if threads_cols.contains("attached_thread_parent_id") {
                    "attached_thread_parent_id"
                } else {
                    "NULL"
                };
                let sql = format!(
                    "SELECT id, rollout_path, {updated_at_expr}, {updated_at_ms_expr}, \
                     {source_expr}, {attached_parent_expr} FROM threads"
                );
                let mut stmt = connection.prepare(&sql)?;
                let rows = stmt.query_map([], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                    ))
                })?;
                for row in rows {
                    let (
                        raw_id,
                        rollout_path,
                        updated_at,
                        updated_at_ms,
                        source,
                        attached_parent,
                    ) = row?;
                    let Some(raw_id) = raw_id else {
                        continue;
                    };
                    let id = raw_id.to_ascii_lowercase();
                    if let Some(parent) = attached_parent
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                    {
                        add_edge(&mut edges, parent, &id);
                    }
                    if let Some(src) = source.as_deref()
                        && let Some(parent) = subagent_parent_id(src)
                    {
                        add_edge(&mut edges, &parent, &id);
                    }

                    let trimmed_rollout = rollout_path
                        .as_deref()
                        .map(str::trim)
                        .unwrap_or("");
                    let updated_secs = updated_at_ms
                        .filter(|ms| *ms > 0)
                        .map(|ms| ms / 1000)
                        .or_else(|| updated_at.filter(|secs| *secs > 0));
                    let recently_updated = updated_secs
                        .is_some_and(|ts| now_secs.saturating_sub(ts) < THREAD_RECENT_GRACE_SECS);
                    let rollout_exists =
                        !trimmed_rollout.is_empty() && fs::symlink_metadata(trimmed_rollout).is_ok();
                    let directly_live = external_live.contains(&id)
                        || trimmed_rollout.is_empty()
                        || rollout_exists
                        || recently_updated;
                    if directly_live {
                        live_ids.insert(id);
                    }
                }
                Ok(())
            };
            read().map_err(|error| format!("无法读取 {} 中的会话记录：{error}", db.display()))?;
        }

        // 沿父子关系传播存活标记，确保现存主会话的所有子代理及现存子代理的父会话一律保留。
        let mut queue: VecDeque<String> = live_ids.iter().cloned().collect();
        while let Some(current) = queue.pop_front() {
            if let Some(neighbors) = edges.get(&current) {
                for neighbor in neighbors {
                    if live_ids.insert(neighbor.clone()) {
                        queue.push_back(neighbor.clone());
                    }
                }
            }
        }

        Ok(Self { ids: live_ids })
    }

    /// 只包含 Codex 数据库与会话索引中登记的会话，不包含仅凭正文文件名识别的会话。
    pub(super) fn load_registered(codex_home: &Path) -> Result<Self, String> {
        let mut ids = HashSet::new();
        for db in codex_database_files(codex_home) {
            let connection = open_read_only(&db)
                .map_err(|error| format!("无法读取 {}：{error}", db.display()))?;
            let mut read = || -> rusqlite::Result<()> {
                collect_column(&connection, "threads", "id", &mut ids)?;
                collect_column(
                    &connection,
                    "thread_spawn_edges",
                    "parent_thread_id",
                    &mut ids,
                )?;
                collect_column(
                    &connection,
                    "thread_spawn_edges",
                    "child_thread_id",
                    &mut ids,
                )?;
                collect_column(&connection, "local_thread_catalog", "thread_id", &mut ids)?;
                Ok(())
            };
            read().map_err(|error| format!("无法读取 {} 中的会话记录：{error}", db.display()))?;
        }

        let index = codex_home.join("session_index.jsonl");
        match fs::read_to_string(&index) {
            Ok(text) => {
                for line in text.lines() {
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(line)
                        && let Some(id) = value.get("id").and_then(serde_json::Value::as_str)
                    {
                        ids.insert(id.to_ascii_lowercase());
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("无法读取会话索引：{error}")),
        }

        Ok(Self { ids })
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.ids.contains(&id.to_ascii_lowercase())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// 收集 Codex 数据库 `thread_attachments` 表中仍在引用的附件 UUID。
pub(super) fn collect_referenced_attachment_ids(
    codex_home: &Path,
) -> Result<HashSet<String>, String> {
    let mut ids = HashSet::new();
    for db in codex_database_files(codex_home) {
        let connection = open_read_only(&db)
            .map_err(|error| format!("无法读取 {}：{error}", db.display()))?;
        let cols = table_columns(&connection, "thread_attachments")
            .map_err(|error| format!("无法读取 {} 中的附件表结构：{error}", db.display()))?;
        if cols.is_empty() {
            continue;
        }
        for col in ["id", "identity_key", "payload"] {
            if !cols.contains(col) {
                continue;
            }
            let mut stmt = connection
                .prepare(&format!("SELECT {col} FROM thread_attachments"))
                .map_err(|error| format!("无法查询 {} 中的附件记录：{error}", db.display()))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, Option<String>>(0))
                .map_err(|error| format!("无法读取 {} 中的附件记录：{error}", db.display()))?;
            for row in rows {
                if let Some(value) =
                    row.map_err(|error| format!("无法解析 {} 中的附件记录：{error}", db.display()))?
                {
                    ids.extend(uuids_in(&value));
                }
            }
        }
    }
    Ok(ids)
}

pub(super) struct OrphanHistory {
    pub thread_ids: Vec<String>,
    pub estimated_bytes: u64,
}

fn history_tables(connection: &Connection) -> rusqlite::Result<Vec<&'static str>> {
    let mut tables = Vec::new();
    for table in THREAD_HISTORY_TABLES {
        if table_columns(connection, table)?.contains("thread_id") {
            tables.push(table);
        }
    }
    Ok(tables)
}

/// 找出线程历史库里不属于任何现存会话的记录，按记录正文长度估算占用。
pub(super) fn inspect_orphan_history(
    db: &Path,
    known: &KnownThreads,
) -> rusqlite::Result<OrphanHistory> {
    let connection = open_read_only(db)?;
    let tables = history_tables(&connection)?;
    let mut all = HashSet::new();
    for table in &tables {
        collect_column(&connection, table, "thread_id", &mut all)?;
    }
    let mut thread_ids: Vec<String> = all
        .into_iter()
        .filter(|id| is_uuid(id) && !known.contains(id))
        .collect();
    thread_ids.sort();

    let mut estimated_bytes = 0u64;
    for table in &tables {
        let columns = table_columns(&connection, table)?;
        let payload = if columns.contains("item_json") {
            "LENGTH(item_json) + 96"
        } else {
            "128"
        };
        let mut statement = connection.prepare(&format!(
            "SELECT COALESCE(SUM({payload}), 0) FROM {table} WHERE thread_id = ?1"
        ))?;
        for id in &thread_ids {
            let bytes: i64 = statement.query_row([id], |row| row.get(0))?;
            estimated_bytes = estimated_bytes.saturating_add(u64::try_from(bytes).unwrap_or(0));
        }
    }
    Ok(OrphanHistory {
        thread_ids,
        estimated_bytes,
    })
}

/// 找出 `state_*.sqlite` 及附属数据库（不含 `thread_history_*.sqlite`）中不属于现存会话的僵尸记录。
pub(super) fn inspect_orphan_state_records(
    db: &Path,
    known: &KnownThreads,
) -> rusqlite::Result<OrphanHistory> {
    let connection = open_read_only(db)?;
    let mut orphan_ids = HashSet::<String>::new();
    let mut estimated_bytes = 0u64;

    let threads_cols = table_columns(&connection, "threads")?;
    if threads_cols.contains("id") && threads_cols.contains("rollout_path") {
        let preview_expr = if threads_cols.contains("preview") {
            "LENGTH(COALESCE(preview, ''))"
        } else {
            "0"
        };
        let first_msg_expr = if threads_cols.contains("first_user_message") {
            "LENGTH(COALESCE(first_user_message, ''))"
        } else {
            "0"
        };
        let sql = format!("SELECT id, 512 + {preview_expr} + {first_msg_expr} FROM threads");
        let mut stmt = connection.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (Some(id), bytes) = row? else {
                continue;
            };
            let lower = id.to_ascii_lowercase();
            if is_uuid(&lower) && !known.contains(&lower) {
                orphan_ids.insert(lower);
                estimated_bytes =
                    estimated_bytes.saturating_add(u64::try_from(bytes).unwrap_or(0));
            }
        }
    }

    let spawn_cols = table_columns(&connection, "thread_spawn_edges")?;
    if spawn_cols.contains("parent_thread_id") && spawn_cols.contains("child_thread_id") {
        let mut stmt =
            connection.prepare("SELECT parent_thread_id, child_thread_id FROM thread_spawn_edges")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })?;
        for row in rows {
            let (Some(parent), Some(child)) = row? else {
                continue;
            };
            let p = parent.to_ascii_lowercase();
            let c = child.to_ascii_lowercase();
            if !known.contains(&p) && !known.contains(&c) {
                if is_uuid(&p) {
                    orphan_ids.insert(p);
                }
                if is_uuid(&c) {
                    orphan_ids.insert(c);
                }
                estimated_bytes = estimated_bytes.saturating_add(128);
            }
        }
    }

    for table in AUX_THREAD_TABLES {
        if !table_columns(&connection, table)?.contains("thread_id") {
            continue;
        }
        let mut stmt = connection.prepare(&format!(
            "SELECT thread_id, COUNT(*) FROM {table} GROUP BY thread_id"
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (Some(tid), count) = row? else {
                continue;
            };
            let lower = tid.to_ascii_lowercase();
            if is_uuid(&lower) && !known.contains(&lower) {
                orphan_ids.insert(lower);
                estimated_bytes = estimated_bytes
                    .saturating_add(u64::try_from(count).unwrap_or(0).saturating_mul(256));
            }
        }
    }

    let mut thread_ids: Vec<String> = orphan_ids.into_iter().collect();
    thread_ids.sort();
    Ok(OrphanHistory {
        thread_ids,
        estimated_bytes,
    })
}

fn wal_file_bytes(db: &Path) -> u64 {
    let mut name = db.as_os_str().to_os_string();
    name.push("-wal");
    fs::symlink_metadata(PathBuf::from(name))
        .ok()
        .filter(|meta| meta.is_file())
        .map_or(0, |meta| meta.len())
}

/// 可回收的数据库空闲页与膨胀 WAL 字节数；支持 `auto_vacuum=2`、`auto_vacuum=0` 与超阈 WAL。
pub(super) fn reclaimable_bytes(db: &Path) -> rusqlite::Result<Option<u64>> {
    let connection = open_read_only(db)?;
    let auto_vacuum: i64 = connection.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    let free: i64 = connection.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let page: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let free_bytes = u64::try_from(free.saturating_mul(page)).unwrap_or(0);
    let wal_bytes = wal_file_bytes(db);

    let reclaim_free = if matches!(auto_vacuum, 0 | 2) && free_bytes >= MIN_COMPACT_FREE_BYTES {
        free_bytes
    } else {
        0
    };
    let reclaim_wal = if wal_bytes >= MIN_COMPACT_WAL_BYTES {
        wal_bytes
    } else {
        0
    };
    let total = reclaim_free.saturating_add(reclaim_wal);
    if total >= MIN_COMPACT_FREE_BYTES {
        Ok(Some(total))
    } else {
        Ok(None)
    }
}

pub(super) fn database_footprint(db: &Path) -> u64 {
    let main = fs::symlink_metadata(db)
        .ok()
        .filter(|meta| meta.is_file())
        .map_or(0, |meta| meta.len());
    main.saturating_add(wal_file_bytes(db))
}

fn verify_database(root: &Path, db: &Path, identity: &FileFingerprint) -> Result<(), String> {
    let meta = ensure_managed_non_symlink_path(root, db).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => "数据库文件已不存在".to_string(),
        _ => format!("路径核验未通过：{error}"),
    })?;
    if !meta.is_file() || !FileFingerprint::from_metadata(&meta).same_identity(identity) {
        return Err("扫描后数据库文件已被替换".to_string());
    }
    Ok(())
}

/// 分批执行增量回收并尝试截断 WAL；遇到占用时停在已完成的位置。
fn compact_incremental(connection: &Connection) -> Result<(), String> {
    for _ in 0..MAX_VACUUM_STEPS {
        let free: i64 = connection
            .query_row("PRAGMA freelist_count", [], |row| row.get(0))
            .map_err(|error| format!("读取空闲页失败：{error}"))?;
        if free <= 0 {
            break;
        }
        // 增量回收每走一步只释放一页，必须把语句执行到结束才会处理完整批次。
        let step = || -> rusqlite::Result<()> {
            let mut statement = connection.prepare(&format!(
                "PRAGMA incremental_vacuum({VACUUM_PAGES_PER_STEP})"
            ))?;
            let mut rows = statement.query([])?;
            while rows.next()?.is_some() {}
            Ok(())
        };
        step().map_err(|error| format!("回收空闲页时数据库正忙，已完成部分保留：{error}"))?;
        let _ = connection
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
            .optional();
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .optional();
    Ok(())
}

/// 按数据库 auto_vacuum 模式回收空闲页并尝试截断 WAL。
fn compact_connection(connection: &Connection) -> Result<(), String> {
    let auto_vacuum: i64 = connection
        .query_row("PRAGMA auto_vacuum", [], |row| row.get(0))
        .map_err(|error| format!("读取数据库回收模式失败：{error}"))?;
    let free: i64 = connection
        .query_row("PRAGMA freelist_count", [], |row| row.get(0))
        .map_err(|error| format!("读取空闲页失败：{error}"))?;
    let page: i64 = connection
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .map_err(|error| format!("读取数据库页大小失败：{error}"))?;
    let free_bytes = u64::try_from(free.saturating_mul(page)).unwrap_or(0);

    if auto_vacuum == 2 && free > 0 {
        compact_incremental(connection)?;
    } else if auto_vacuum == 0 && free_bytes >= MIN_COMPACT_FREE_BYTES {
        let _ = connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .optional();
        connection
            .execute_batch("VACUUM;")
            .map_err(|error| format!("数据库正忙，已跳过整理：{error}"))?;
        let _ = connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .optional();
    } else {
        let _ = connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .optional();
    }
    Ok(())
}

pub(super) struct DatabaseOutcome {
    pub freed_bytes: u64,
    pub affected: usize,
    pub skipped: usize,
}

pub(super) fn compact_database(
    root: &Path,
    db: &Path,
    identity: &FileFingerprint,
) -> Result<DatabaseOutcome, String> {
    verify_database(root, db, identity)?;
    let before = database_footprint(db);
    let wal_before = wal_file_bytes(db);
    let connection = open_read_write(db).map_err(|error| format!("无法打开数据库：{error}"))?;
    let free: i64 = connection
        .query_row("PRAGMA freelist_count", [], |row| row.get(0))
        .map_err(|error| format!("读取空闲页失败：{error}"))?;
    let page: i64 = connection
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .map_err(|error| format!("读取数据库页大小失败：{error}"))?;
    let free_bytes = u64::try_from(free.saturating_mul(page)).unwrap_or(0);
    if free <= 0 && wal_before == 0 {
        return Err("空闲空间已在其他清理步骤中回收".to_string());
    }
    let wal_only = free_bytes < MIN_COMPACT_FREE_BYTES;
    compact_connection(&connection)?;
    drop(connection);
    let freed_bytes = before.saturating_sub(database_footprint(db));
    if wal_only && freed_bytes == 0 {
        return Err("数据库正被读取，WAL 日志暂无法截断".to_string());
    }
    Ok(DatabaseOutcome {
        freed_bytes,
        affected: 1,
        skipped: 0,
    })
}

/// 重新核对会话来源后分批删除 `state_*.sqlite` 与附属库中的僵尸会话/孤立子代理记录，最后整理空间。
pub(super) fn delete_orphan_state_threads(
    codex_home: &Path,
    db: &Path,
    identity: &FileFingerprint,
    thread_ids: &[String],
) -> Result<DatabaseOutcome, String> {
    verify_database(codex_home, db, identity)?;
    let known = KnownThreads::load(codex_home)?;
    if known.is_empty() {
        return Err("未找到任何现存会话记录，已停止清理以免误删".to_string());
    }
    let (stale, pending): (Vec<&String>, Vec<&String>) =
        thread_ids.iter().partition(|id| known.contains(id));
    if pending.is_empty() {
        return Ok(DatabaseOutcome {
            freed_bytes: 0,
            affected: 0,
            skipped: stale.len(),
        });
    }

    let before = database_footprint(db);
    let mut connection = open_read_write(db).map_err(|error| format!("无法打开数据库：{error}"))?;
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|error| format!("开启外键约束失败：{error}"))?;

    let threads_cols = table_columns(&connection, "threads")
        .map_err(|error| format!("读取表结构失败：{error}"))?;
    let has_threads = threads_cols.contains("id") && threads_cols.contains("rollout_path");
    let spawn_cols = table_columns(&connection, "thread_spawn_edges")
        .map_err(|error| format!("读取表结构失败：{error}"))?;
    let has_spawn_edges =
        spawn_cols.contains("parent_thread_id") && spawn_cols.contains("child_thread_id");
    let mut child_tables = Vec::new();
    for table in STATE_THREAD_CHILD_TABLES {
        if table_columns(&connection, table)
            .map_err(|error| format!("读取表结构失败：{error}"))?
            .contains("thread_id")
        {
            child_tables.push(table);
        }
    }

    for batch in pending.chunks(DELETE_STATE_THREADS_PER_TRANSACTION) {
        let transaction = connection
            .transaction()
            .map_err(|error| format!("数据库正忙：{error}"))?;
        for id in batch {
            if has_spawn_edges {
                transaction
                    .execute(
                        "DELETE FROM thread_spawn_edges WHERE parent_thread_id = ?1 OR child_thread_id = ?1",
                        [id],
                    )
                    .map_err(|error| format!("删除会话 {id} 的子代理关系失败：{error}"))?;
            }
            for table in &child_tables {
                transaction
                    .execute(&format!("DELETE FROM {table} WHERE thread_id = ?1"), [id])
                    .map_err(|error| format!("删除会话 {id} 的附属记录失败：{error}"))?;
            }
            if has_threads {
                transaction
                    .execute("DELETE FROM threads WHERE id = ?1", [id])
                    .map_err(|error| format!("删除僵尸会话 {id} 失败：{error}"))?;
            }
        }
        transaction
            .commit()
            .map_err(|error| format!("提交删除失败：{error}"))?;
    }
    let affected = pending.len();
    let skipped = stale.len();
    compact_connection(&connection)?;
    drop(connection);
    Ok(DatabaseOutcome {
        freed_bytes: before.saturating_sub(database_footprint(db)),
        affected,
        skipped,
    })
}

/// 重新核对会话来源后逐个删除已删除会话的历史记录，最后回收空闲页。
pub(super) fn delete_orphan_history(
    codex_home: &Path,
    db: &Path,
    identity: &FileFingerprint,
    thread_ids: &[String],
) -> Result<DatabaseOutcome, String> {
    verify_database(codex_home, db, identity)?;
    let known = KnownThreads::load(codex_home)?;
    if known.is_empty() {
        return Err("未找到任何现存会话记录，已停止清理以免误删".to_string());
    }
    let before = database_footprint(db);
    let mut connection = open_read_write(db).map_err(|error| format!("无法打开数据库：{error}"))?;
    let tables = history_tables(&connection).map_err(|error| format!("读取表结构失败：{error}"))?;
    let (stale, pending): (Vec<&String>, Vec<&String>) =
        thread_ids.iter().partition(|id| known.contains(id));
    // 小批量提交：单个事务很短，Codex 的写入可以穿插进行。
    for batch in pending.chunks(DELETE_THREADS_PER_TRANSACTION) {
        let transaction = connection
            .transaction()
            .map_err(|error| format!("数据库正忙：{error}"))?;
        for id in batch {
            for table in &tables {
                transaction
                    .execute(&format!("DELETE FROM {table} WHERE thread_id = ?1"), [id])
                    .map_err(|error| format!("删除会话 {id} 的历史失败：{error}"))?;
            }
        }
        transaction
            .commit()
            .map_err(|error| format!("提交删除失败：{error}"))?;
    }
    let affected = pending.len();
    let skipped = stale.len();
    compact_connection(&connection)?;
    drop(connection);
    Ok(DatabaseOutcome {
        freed_bytes: before.saturating_sub(database_footprint(db)),
        affected,
        skipped,
    })
}
