//! Codex 会话来源核对与数据库维护：判断哪些会话 ID 已不属于任何现存会话，
//! 并在 Codex 数据库内删除这些会话的派生历史、回收空闲页。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::fs_util::{FileFingerprint, ensure_managed_non_symlink_path};
use crate::sqlite_util::table_columns;

const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(3);
/// 每次增量回收的页数；分批提交，让 Codex 的写入可以穿插进行。
const VACUUM_PAGES_PER_STEP: i64 = 2048;
const MAX_VACUUM_STEPS: usize = 4096;
const DELETE_THREADS_PER_TRANSACTION: usize = 16;
/// 低于该大小的空闲空间不单独列出。
pub(super) const MIN_COMPACT_BYTES: u64 = 4 * 1024 * 1024;
pub(super) const THREAD_HISTORY_TABLES: [&str; 4] = [
    "thread_items",
    "thread_realtime_items",
    "thread_turns",
    "thread_history_projection_state",
];

fn is_uuid(value: &str) -> bool {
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
    (name.ends_with(".sqlite") || name.ends_with(".sqlite3") || name.ends_with(".db"))
        && !name.starts_with('.')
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

/// 所有仍然存在的会话 ID：Codex 会话表、子代理关系、桌面端会话目录、会话索引与磁盘上的会话正文。
/// 任一来源读取失败都返回错误，调用方据此放弃判定，避免误把现存会话当成已删除。
pub(super) struct KnownThreads {
    ids: HashSet<String>,
}

impl KnownThreads {
    pub(super) fn load(codex_home: &Path) -> Result<Self, String> {
        let mut known = Self::load_registered(codex_home)?;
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
                        known
                            .ids
                            .extend(uuids_in(&entry.file_name().to_string_lossy()));
                    }
                }
            }
        }
        Ok(known)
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

/// 增量 auto_vacuum 模式下可回收的空闲页字节数；其他模式返回 `None`。
pub(super) fn reclaimable_bytes(db: &Path) -> rusqlite::Result<Option<u64>> {
    let connection = open_read_only(db)?;
    let auto_vacuum: i64 = connection.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    if auto_vacuum != 2 {
        return Ok(None);
    }
    let free: i64 = connection.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    let page: i64 = connection.query_row("PRAGMA page_size", [], |row| row.get(0))?;
    Ok(Some(u64::try_from(free.saturating_mul(page)).unwrap_or(0)))
}

pub(super) fn database_footprint(db: &Path) -> u64 {
    let wal = {
        let mut name = db.as_os_str().to_os_string();
        name.push("-wal");
        PathBuf::from(name)
    };
    [db.to_path_buf(), wal]
        .iter()
        .filter_map(|path| fs::symlink_metadata(path).ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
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
fn compact(connection: &Connection) -> Result<(), String> {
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
    let connection = open_read_write(db).map_err(|error| format!("无法打开数据库：{error}"))?;
    let free: i64 = connection
        .query_row("PRAGMA freelist_count", [], |row| row.get(0))
        .map_err(|error| format!("读取空闲页失败：{error}"))?;
    if free <= 0 {
        return Err("空闲空间已在其他清理步骤中回收".to_string());
    }
    compact(&connection)?;
    drop(connection);
    Ok(DatabaseOutcome {
        freed_bytes: before.saturating_sub(database_footprint(db)),
        affected: 1,
        skipped: 0,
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
    compact(&connection)?;
    drop(connection);
    Ok(DatabaseOutcome {
        freed_bytes: before.saturating_sub(database_footprint(db)),
        affected,
        skipped,
    })
}
