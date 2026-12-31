//! Codex 会话来源核对与数据库维护：判断哪些会话 ID 已不属于任何现存会话
//! （含 `state_*.sqlite` 中 rollout 缺失且无存活关联的僵尸会话与孤立子代理），
//! 并在受管 SQLite 数据库内分批删除派生/僵尸记录、回收空闲页与截断膨胀 WAL。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};

use crate::fs_util::{FileFingerprint, ensure_managed_non_symlink_path};
use crate::session_sources::{
    SESSION_REFERENCE_COLUMNS, codex_database_files, file_session_ids, is_uuid, uuids_in,
    visit_all_files,
};
use crate::sqlite_util::table_columns;

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(3);
/// 每次增量回收的页数；分批提交，让 Codex 的写入可以穿插进行。
const VACUUM_PAGES_PER_STEP: i64 = 2048;
const MAX_VACUUM_STEPS: usize = 4096;
const DELETE_HISTORY_THREADS_PER_TRANSACTION: usize = 16;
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
// 删除顺序受外键约束，先清除父子关系和附属记录，再删除主会话。
const STATE_THREAD_TABLES: [&str; 11] = [
    "thread_spawn_edges",
    "thread_read_receipts",
    "session_model_ids",
    "guardian_review_feedback",
    "thread_dynamic_tools",
    "thread_attachments",
    "queued_items",
    "queued_thread_revisions",
    "thread_goals",
    "thread_turn_summaries",
    "threads",
];
const AUX_THREAD_TABLES: [&str; 4] = [
    "queued_items",
    "queued_thread_revisions",
    "thread_goals",
    "thread_turn_summaries",
];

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

pub(super) fn session_index_ids(home: &Path) -> Result<Vec<String>, String> {
    let path = home.join("session_index.jsonl");
    let file = match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => {
            fs::File::open(&path).map_err(|error| format!("打开会话索引失败：{error}"))?
        }
        Ok(_) => return Err(format!("会话索引不是普通文件：{}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("读取会话索引属性失败：{error}")),
    };
    use std::io::BufRead;
    let mut ids = Vec::new();
    for (index, line) in std::io::BufReader::new(file).lines().enumerate() {
        let number = index + 1;
        let line = line.map_err(|error| format!("读取会话索引第 {number} 行失败：{error}"))?;
        if line.trim().is_empty() {
            continue;
        }
        let row: serde_json::Value = serde_json::from_str(&line)
            .map_err(|error| format!("解析会话索引第 {number} 行失败：{error}"))?;
        let id = row
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("会话索引第 {number} 行缺少有效的 id"))?;
        ids.push(id.to_ascii_lowercase());
    }
    Ok(ids)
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

fn has_rollout_path(columns: &HashSet<String>) -> bool {
    columns.contains("id") && columns.contains("rollout_path")
}

fn has_spawn_edges(columns: &HashSet<String>) -> bool {
    columns.contains("parent_thread_id") && columns.contains("child_thread_id")
}

fn visit_spawn_edges(
    connection: &Connection,
    mut visit: impl FnMut(String, String),
) -> rusqlite::Result<()> {
    if has_spawn_edges(&table_columns(connection, "thread_spawn_edges")?) {
        let mut stmt = connection
            .prepare("SELECT parent_thread_id, child_thread_id FROM thread_spawn_edges")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let (Some(parent), Some(child)) = (row.get(0)?, row.get(1)?) {
                visit(parent, child);
            }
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

fn load_external_live_ids(codex_home: &Path) -> Result<HashSet<String>, String> {
    let mut ids = HashSet::new();
    visit_all_files(codex_home, |entry| {
        ids.extend(file_session_ids(
            entry,
            &entry.file_name().to_string_lossy(),
        )?);
        Ok(())
    })
    .map_err(|error| format!("{error:#}"))?;
    ids.extend(session_index_ids(codex_home)?);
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
        Self::from_databases(codex_home, &codex_database_files(codex_home)?)
    }

    pub(super) fn from_databases(codex_home: &Path, dbs: &[PathBuf]) -> Result<Self, String> {
        let mut live_ids = load_external_live_ids(codex_home)?;
        let mut edges = HashMap::<String, Vec<String>>::new();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        for db in dbs {
            let connection = open_read_only(db)
                .map_err(|error| format!("无法读取 {}：{error}", db.display()))?;
            let mut read = || -> anyhow::Result<()> {
                collect_column(
                    &connection,
                    "local_thread_catalog",
                    "thread_id",
                    &mut live_ids,
                )?;
                let threads_cols = table_columns(&connection, "threads")?;
                let has_rollout_path_schema = has_rollout_path(&threads_cols);
                visit_spawn_edges(&connection, |parent, child| {
                    add_edge(&mut edges, &parent, &child);
                    if !has_rollout_path_schema {
                        live_ids.insert(parent.to_ascii_lowercase());
                        live_ids.insert(child.to_ascii_lowercase());
                    }
                })?;

                if !threads_cols.contains("id") {
                    return Ok(());
                }
                if !has_rollout_path_schema {
                    collect_column(&connection, "threads", "id", &mut live_ids)?;
                    return Ok(());
                }

                let optional = [
                    "updated_at",
                    "updated_at_ms",
                    "source",
                    "attached_thread_parent_id",
                ]
                .map(|column| {
                    if threads_cols.contains(column) {
                        column
                    } else {
                        "NULL"
                    }
                })
                .join(", ");
                let sql = format!("SELECT id, rollout_path, {optional} FROM threads");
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
                    let (raw_id, rollout_path, updated_at, updated_at_ms, source, attached_parent) =
                        row?;
                    let Some(mut id) = raw_id else {
                        continue;
                    };
                    id.make_ascii_lowercase();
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

                    let trimmed_rollout = rollout_path.as_deref().map(str::trim).unwrap_or("");
                    let updated_secs = updated_at_ms
                        .filter(|ms| *ms > 0)
                        .map(|ms| ms / 1000)
                        .or_else(|| updated_at.filter(|secs| *secs > 0));
                    let recently_updated = updated_secs
                        .is_some_and(|ts| now_secs.saturating_sub(ts) < THREAD_RECENT_GRACE_SECS);
                    if live_ids.contains(&id) {
                        continue;
                    }
                    // Codex 索引也会存相对路径。只有确实不存在才允许列为残留。
                    let exists = || match fs::symlink_metadata(codex_home.join(trimmed_rollout)) {
                        Ok(_) => Ok(true),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                        Err(error) => Err(anyhow::anyhow!(
                            "无法核对会话 {id} 的正文路径 {trimmed_rollout}：{error}"
                        )),
                    };
                    if trimmed_rollout.is_empty() || recently_updated || exists()? {
                        live_ids.insert(id);
                    }
                }
                Ok(())
            };
            read().map_err(|error| format!("无法读取 {} 中的会话记录：{error}", db.display()))?;
        }

        // 沿父子关系传播存活标记，确保现存主会话的所有子代理及现存子代理的父会话一律保留。
        let mut pending: Vec<_> = edges.keys().filter(|id| live_ids.contains(*id)).collect();
        while let Some(current) = pending.pop() {
            if let Some(neighbors) = edges.get(current) {
                for neighbor in neighbors {
                    if live_ids.insert(neighbor.clone()) {
                        pending.push(neighbor);
                    }
                }
            }
        }

        Ok(Self { ids: live_ids })
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.ids.contains(id)
            || (id.bytes().any(|b| b.is_ascii_uppercase())
                && self.ids.contains(&id.to_ascii_lowercase()))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// 预览和执行使用相同的登记来源，保留没有正文但仍被其他表引用的会话。
pub(super) fn registered_database_ids(home: &Path) -> Result<HashSet<String>, String> {
    let mut ids = HashSet::new();
    for db in codex_database_files(home)? {
        let connection =
            open_read_only(&db).map_err(|error| format!("无法读取 {}：{error}", db.display()))?;
        for &(table, column) in SESSION_REFERENCE_COLUMNS {
            collect_column(&connection, table, column, &mut ids).map_err(|error| {
                format!("读取 {} 的 {table}.{column} 失败：{error}", db.display())
            })?;
        }
    }
    Ok(ids)
}

/// 收集 Codex 数据库 `thread_attachments` 表中仍在引用的附件 UUID。
pub(super) fn collect_referenced_attachment_ids(
    codex_home: &Path,
) -> Result<HashSet<String>, String> {
    let mut ids = HashSet::new();
    for db in codex_database_files(codex_home)? {
        let connection =
            open_read_only(&db).map_err(|error| format!("无法读取 {}：{error}", db.display()))?;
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

/// 找出线程历史库里不属于任何现存会话的记录，按记录正文长度估算占用。
pub(super) fn inspect_orphan_history(
    db: &Path,
    known: &KnownThreads,
) -> rusqlite::Result<OrphanHistory> {
    let connection = open_read_only(db)?;
    let mut orphans = HashSet::new();
    let mut estimated_bytes = 0u64;
    for table in THREAD_HISTORY_TABLES {
        let columns = table_columns(&connection, table)?;
        if !columns.contains("thread_id") {
            continue;
        }
        // 只读 ID 和字节数，不把正文取回内存，也不对每个孤立 ID 重扫全表。
        let payload = if columns.contains("item_json") {
            "96 + COALESCE(octet_length(item_json), 0)"
        } else {
            "128"
        };
        let mut stmt = connection.prepare(&format!(
            "SELECT thread_id, {payload} FROM {table} WHERE thread_id IS NOT NULL"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            if is_uuid(&id) && !known.contains(&id) {
                orphans.insert(id);
                estimated_bytes += row.get::<_, u64>(1)?;
            }
        }
    }
    let mut thread_ids = orphans.into_iter().collect::<Vec<_>>();
    thread_ids.sort_unstable();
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
    if has_rollout_path(&threads_cols) {
        let preview_expr = if threads_cols.contains("preview") {
            "COALESCE(octet_length(preview), 0)"
        } else {
            "0"
        };
        let first_msg_expr = if threads_cols.contains("first_user_message") {
            "COALESCE(octet_length(first_user_message), 0)"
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
            if is_uuid(&id) && !known.contains(&id) {
                orphan_ids.insert(id);
                estimated_bytes = estimated_bytes.saturating_add(u64::try_from(bytes).unwrap_or(0));
            }
        }
    }

    visit_spawn_edges(&connection, |parent, child| {
        if !known.contains(&parent) && !known.contains(&child) {
            for id in [parent, child] {
                if is_uuid(&id) {
                    orphan_ids.insert(id);
                }
            }
            estimated_bytes = estimated_bytes.saturating_add(128);
        }
    })?;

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
            if is_uuid(&tid) && !known.contains(&tid) {
                orphan_ids.insert(tid);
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

fn database_space(connection: &Connection) -> rusqlite::Result<(i64, u64)> {
    let auto_vacuum: i64 = connection.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    let free: i64 = connection.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let page: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    let free_bytes = u64::try_from(free.saturating_mul(page)).unwrap_or(0);
    Ok((auto_vacuum, free_bytes))
}

/// 可回收的数据库空闲页与膨胀 WAL 字节数；支持 `auto_vacuum=2`、`auto_vacuum=0` 与超阈 WAL。
pub(super) fn reclaimable_bytes(db: &Path) -> rusqlite::Result<Option<u64>> {
    let connection = open_read_only(db)?;
    let (auto_vacuum, free_bytes) = database_space(&connection)?;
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
    Ok((total >= MIN_COMPACT_FREE_BYTES).then_some(total))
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

/// 只在批次之间让出写入时间，最后一批完成后直接整理 WAL。
fn compact_incremental(connection: &Connection) -> Result<(), String> {
    let busy = |error| format!("回收空闲页时数据库正忙，已完成部分保留：{error}");
    let mut statement = connection
        .prepare(&format!(
            "PRAGMA incremental_vacuum({VACUUM_PAGES_PER_STEP})"
        ))
        .map_err(busy)?;
    for step in 0..MAX_VACUUM_STEPS {
        if step > 0 {
            let free: i64 = connection
                .query_row("PRAGMA freelist_count", [], |row| row.get(0))
                .map_err(|error| format!("读取空闲页失败：{error}"))?;
            if free <= 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        // 增量回收每走一步只释放一页，必须把语句执行到结束才会处理完整批次。
        let mut rows = statement.query([]).map_err(busy)?;
        while rows.next().map_err(busy)?.is_some() {}
        let _ = connection.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()));
    }
    Ok(())
}

/// 单独整理时传入原 WAL 大小，以便识别已在其他步骤回收的空间。
fn compact_connection(connection: &Connection, wal_before: Option<u64>) -> Result<u64, String> {
    let (auto_vacuum, free_bytes) =
        database_space(connection).map_err(|error| format!("读取数据库空间失败：{error}"))?;
    if free_bytes == 0 && wal_before == Some(0) {
        return Err("空闲空间已在其他清理步骤中回收".to_string());
    }
    let truncate_wal = || {
        let _ = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    };
    if auto_vacuum == 2 && free_bytes > 0 {
        compact_incremental(connection)?;
    } else if auto_vacuum == 0 && free_bytes >= MIN_COMPACT_FREE_BYTES {
        truncate_wal();
        connection
            .execute_batch("VACUUM;")
            .map_err(|error| format!("数据库正忙，已跳过整理：{error}"))?;
    }
    truncate_wal();
    Ok(free_bytes)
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
    let free_bytes = compact_connection(&connection, Some(wal_before))?;
    let wal_only = free_bytes < MIN_COMPACT_FREE_BYTES;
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

enum ThreadDatabase {
    State,
    History,
}

pub(super) fn delete_orphan_state_threads(
    home: &Path,
    db: &Path,
    identity: &FileFingerprint,
    ids: &[String],
) -> Result<DatabaseOutcome, String> {
    delete_orphan_threads(home, db, identity, ids, ThreadDatabase::State)
}

pub(super) fn delete_orphan_history(
    home: &Path,
    db: &Path,
    identity: &FileFingerprint,
    ids: &[String],
) -> Result<DatabaseOutcome, String> {
    delete_orphan_threads(home, db, identity, ids, ThreadDatabase::History)
}

/// 执行前重新核对所有会话来源。每批单独提交，让 Codex 可以在两批之间写入。
fn delete_orphan_threads(
    home: &Path,
    db: &Path,
    identity: &FileFingerprint,
    ids: &[String],
    kind: ThreadDatabase,
) -> Result<DatabaseOutcome, String> {
    verify_database(home, db, identity)?;
    let known = KnownThreads::load(home)?;
    if known.is_empty() {
        return Err("未找到任何现存会话记录，已停止清理以免误删".to_string());
    }
    let pending: Vec<_> = ids.iter().filter(|id| !known.contains(id)).collect();
    let skipped = ids.len() - pending.len();
    if matches!(kind, ThreadDatabase::State) && pending.is_empty() {
        return Ok(DatabaseOutcome {
            freed_bytes: 0,
            affected: 0,
            skipped,
        });
    }

    let before = database_footprint(db);
    let connection = open_read_write(db).map_err(|error| format!("无法打开数据库：{error}"))?;
    let (limit, tables, subject) = match kind {
        ThreadDatabase::State => {
            connection
                .execute_batch("PRAGMA foreign_keys = ON;")
                .map_err(|error| format!("开启外键约束失败：{error}"))?;
            (
                DELETE_STATE_THREADS_PER_TRANSACTION,
                STATE_THREAD_TABLES.as_slice(),
                "会话附属记录",
            )
        }
        ThreadDatabase::History => (
            DELETE_HISTORY_THREADS_PER_TRANSACTION,
            THREAD_HISTORY_TABLES.as_slice(),
            "会话历史",
        ),
    };
    // 两列关系共用编号参数，每张表只编译一次删除语句。尾批空位绑定 NULL。
    let width = limit.min(pending.len());
    let params = (1..=width)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let mut deletes = Vec::new();
    for &table in tables {
        let columns = table_columns(&connection, table).map_err(|error| match kind {
            ThreadDatabase::State => format!("读取 {table} 表结构失败：{error}"),
            ThreadDatabase::History => format!("读取表结构失败：{error}"),
        })?;
        if pending.is_empty() {
            continue;
        }
        let (condition, label) = match table {
            "thread_spawn_edges" if has_spawn_edges(&columns) => (
                format!("parent_thread_id IN ({params}) OR child_thread_id IN ({params})"),
                "子代理关系",
            ),
            "threads" if has_rollout_path(&columns) => (format!("id IN ({params})"), "僵尸会话"),
            "threads" | "thread_spawn_edges" => continue,
            _ if columns.contains("thread_id") => (format!("thread_id IN ({params})"), subject),
            _ => continue,
        };
        let failed = move |error| format!("删除 {table} 中的{label}失败：{error}");
        let stmt = connection
            .prepare(&format!("DELETE FROM {table} WHERE {condition}"))
            .map_err(failed)?;
        deletes.push((stmt, failed));
    }
    for batch in pending.chunks(limit) {
        let transaction = connection
            .unchecked_transaction()
            .map_err(|error| format!("数据库正忙：{error}"))?;
        for (stmt, failed) in &mut deletes {
            let ids = (0..width).map(|i| batch.get(i));
            stmt.execute(rusqlite::params_from_iter(ids))
                .map_err(failed)?;
        }
        transaction
            .commit()
            .map_err(|error| format!("提交删除失败：{error}"))?;
    }
    drop(deletes);
    compact_connection(&connection, None)?;
    drop(connection);
    Ok(DatabaseOutcome {
        freed_bytes: before.saturating_sub(database_footprint(db)),
        affected: pending.len(),
        skipped,
    })
}
