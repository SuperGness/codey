use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::fs_util::{atomic_write_preserving_permissions as atomic_write, timestamp_millis};
use crate::session_sources::{
    SESSION_REFERENCE_COLUMNS, codex_database_files, file_session_ids, visit_all_files,
};
use crate::sqlite_util::table_columns;

const BACKUP_KEEP_COUNT: usize = 5;
const MANAGED_BY: &str = "Codey session index cleanup";
const CLEANUP_MARKER_VERSION: u32 = 1;
const CLEANUP_MARKER_FILE: &str = "tmp/codey-session-index-cleanup-marker-v1.json";
// ponytail: startup cleanup is best-effort; cap lock waiting so a busy Codex
// database cannot add one long timeout per database to the critical path.
const STARTUP_SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionIndexCleanupReport {
    pub scanned_entries: usize,
    pub live_threads: usize,
    pub pruned_entries: usize,
    pub backup_dir: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CleanupCandidate {
    id: String,
    thread_name: String,
    updated_at: String,
    #[serde(skip)]
    source_line_index: usize,
}

#[derive(Debug)]
struct CleanupPlan {
    path: PathBuf,
    original_text: String,
    scanned_entries: usize,
    candidates: Vec<CleanupCandidate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexSignature {
    len: u64,
    modified_ns: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CleanupMarker {
    version: u32,
    index: IndexSignature,
    validated_at_ms: u128,
}

struct CleanupLock {
    path: PathBuf,
}

impl CleanupLock {
    fn acquire(home: &Path) -> Result<Self> {
        let path = home.join("tmp/codey-session-index-cleanup.lock");
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&path)
            .with_context(|| format!("无法创建会话索引清理锁，{}", path.display()))?;
        let lock = Self { path };
        let owner_bytes = serde_json::to_vec(&json!({
            "pid": std::process::id(),
            "startedAt": timestamp_millis(),
        }))?;
        crate::fs_util::atomic_write_private_with_parent(
            &lock.path.join("owner.json"),
            &owner_bytes,
        )?;
        Ok(lock)
    }
}

impl Drop for CleanupLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Removes exact-shape entries from `session_index.jsonl` when their thread ID
/// is absent from both rollout files and every known Codex SQLite reference.
///
/// This is intended to run before Codey launches its Codex instance. The
/// source snapshot is checked again immediately before an atomic replacement,
/// and the original index is backed up first.
pub fn cleanup(home: &Path) -> Result<SessionIndexCleanupReport> {
    let index_path = home.join("session_index.jsonl");
    match fs::symlink_metadata(&index_path) {
        Ok(meta) if meta.is_file() && !crate::fs_util::is_symlink_or_reparse_point(&meta) => {}
        Ok(_) => anyhow::bail!("会话索引必须是普通文件，{}", index_path.display()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SessionIndexCleanupReport::default());
        }
        Err(error) => return Err(error).context("读取会话索引属性失败"),
    }
    if cleanup_marker_matches(home, &index_path) {
        return Ok(SessionIndexCleanupReport::default());
    }
    let _lock = CleanupLock::acquire(home)?;
    // A concurrent cleanup can finish between the lock-free fast-path check
    // above and acquiring the directory lock.
    if cleanup_marker_matches(home, &index_path) {
        return Ok(SessionIndexCleanupReport::default());
    }
    let mut plan = plan_cleanup(&index_path)?;
    if plan.candidates.is_empty() {
        record_cleanup_marker_for_unchanged_plan(home, &plan);
        return Ok(SessionIndexCleanupReport {
            scanned_entries: plan.scanned_entries,
            ..SessionIndexCleanupReport::default()
        });
    }
    let live_thread_ids = collect_live_thread_ids(home, &plan.candidates)?;
    // A discoverable schema (including an old empty catalog) is not evidence
    // that every indexed thread was deleted. If no candidate can be confirmed
    // live, keep the whole index and retry discovery on a later startup.
    if live_thread_ids.is_empty() {
        return Ok(SessionIndexCleanupReport {
            scanned_entries: plan.scanned_entries,
            ..SessionIndexCleanupReport::default()
        });
    }
    plan.candidates
        .retain(|candidate| !live_thread_ids.contains(&candidate.id.to_ascii_lowercase()));
    if plan.candidates.is_empty() {
        record_cleanup_marker_for_unchanged_plan(home, &plan);
        return Ok(SessionIndexCleanupReport {
            scanned_entries: plan.scanned_entries,
            live_threads: live_thread_ids.len(),
            ..SessionIndexCleanupReport::default()
        });
    }
    let report = apply_cleanup_plan(home, plan, live_thread_ids.len())?;
    record_cleanup_marker(home, &index_path);
    Ok(report)
}

fn apply_cleanup_plan(
    home: &Path,
    plan: CleanupPlan,
    live_threads: usize,
) -> Result<SessionIndexCleanupReport> {
    let next_text = filtered_index_text(&plan);
    let pruned_entries = plan.candidates.len();
    let backup_dir = create_backup(home, &plan, pruned_entries)?;
    let current_bytes = fs::read(&plan.path)
        .with_context(|| format!("重新读取会话索引失败：{}", plan.path.display()))?;
    if current_bytes != plan.original_text.as_bytes() {
        anyhow::bail!(
            "扫描后会话索引已变化，清理已中止。备份位于 {}",
            backup_dir.display()
        );
    }
    atomic_write(&plan.path, next_text.as_bytes())
        .with_context(|| format!("原子写入会话索引失败：{}", plan.path.display()))?;
    prune_backups(home)?;
    Ok(SessionIndexCleanupReport {
        scanned_entries: plan.scanned_entries,
        live_threads,
        pruned_entries,
        backup_dir: Some(backup_dir.to_string_lossy().into_owned()),
    })
}

fn collect_live_thread_ids(home: &Path, entries: &[CleanupCandidate]) -> Result<HashSet<String>> {
    let mut candidates: HashSet<_> = entries
        .iter()
        .map(|entry| entry.id.to_ascii_lowercase())
        .collect();
    let mut live = HashSet::new();
    visit_all_files(home, |entry| {
        let filename = entry.file_name();
        let name = filename.to_string_lossy();
        if live.len() == candidates.len()
            || !name.starts_with("rollout-")
            || !(name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
        {
            return Ok(());
        }
        live.extend(
            file_session_ids(entry, &name)?
                .into_iter()
                .filter(|id| candidates.contains(id)),
        );
        Ok(())
    })?;
    let total = candidates.len();
    if live.len() < total {
        // 用原值和常见的 UUID 大小写形式查找，以便 SQLite 直接使用列上的索引。
        candidates.retain(|id| !live.contains(id));
        for entry in entries {
            if !live.contains(&entry.id.to_ascii_lowercase()) {
                candidates.insert(entry.id.clone());
                candidates.insert(entry.id.to_ascii_uppercase());
            }
        }
        let keys = serde_json::to_string(&candidates)?;
        let (catalogs, others): (Vec<_>, Vec<_>) = codex_database_files(home)
            .map_err(anyhow::Error::msg)?
            .into_iter()
            .partition(|path| {
                path.parent() != Some(home)
                    || path
                        .file_name()
                        .is_some_and(|name| name == "state_5.sqlite")
            });
        // 其他库中的引用同样能保护会话，但不能单独作为删除其他历史的依据。
        for databases in [catalogs, others] {
            for path in databases {
                collect_sqlite_thread_ids(&path, &keys, &mut live)
                    .with_context(|| format!("核对会话引用失败，{}", path.display()))?;
                if live.len() == total {
                    return Ok(live);
                }
            }
            if live.is_empty() {
                break;
            }
        }
    }
    Ok(live)
}

fn collect_sqlite_thread_ids(path: &Path, keys: &str, live: &mut HashSet<String>) -> Result<()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("只读打开 Codex 数据库失败，{}", path.display()))?;
    db.busy_timeout(STARTUP_SQLITE_BUSY_TIMEOUT)?;
    for &(table, column) in SESSION_REFERENCE_COLUMNS {
        if !table_columns(&db, table)?.contains(column) {
            continue;
        }
        // 整个集合只绑定一个参数。无索引的引用列也只需扫描一次。
        let mut statement = db.prepare(&format!(
            "SELECT DISTINCT {column} FROM {table} WHERE {column} IN (SELECT value FROM json_each(?1))"
        ))?;
        let mut rows = statement.query([keys])?;
        while let Some(row) = rows.next()? {
            live.insert(row.get_ref(0)?.as_str()?.to_ascii_lowercase());
        }
    }
    Ok(())
}

fn cleanup_marker_path(home: &Path) -> PathBuf {
    home.join(CLEANUP_MARKER_FILE)
}

fn index_signature(path: &Path) -> Result<IndexSignature> {
    let metadata = fs::metadata(path)
        .with_context(|| format!("读取会话索引元数据失败：{}", path.display()))?;
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok());
    Ok(IndexSignature {
        len: metadata.len(),
        modified_ns,
    })
}

fn cleanup_marker_matches(home: &Path, index_path: &Path) -> bool {
    let Ok(index) = index_signature(index_path) else {
        return false;
    };
    if index.modified_ns.is_none() {
        return false;
    }
    let Ok(bytes) = fs::read(cleanup_marker_path(home)) else {
        return false;
    };
    serde_json::from_slice::<CleanupMarker>(&bytes)
        .is_ok_and(|marker| marker.version == CLEANUP_MARKER_VERSION && marker.index == index)
}

fn write_cleanup_marker(home: &Path, index_path: &Path) -> Result<()> {
    let path = cleanup_marker_path(home);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let marker = CleanupMarker {
        version: CLEANUP_MARKER_VERSION,
        index: index_signature(index_path)?,
        validated_at_ms: timestamp_millis(),
    };
    atomic_write(&path, &serde_json::to_vec_pretty(&marker)?)
}

fn record_cleanup_marker(home: &Path, index_path: &Path) {
    // The marker is only a performance hint. A write failure must not turn a
    // successful, already-committed cleanup into a startup failure.
    let _ = write_cleanup_marker(home, index_path);
}

fn record_cleanup_marker_for_unchanged_plan(home: &Path, plan: &CleanupPlan) {
    if fs::read(&plan.path).is_ok_and(|current| current == plan.original_text.as_bytes()) {
        record_cleanup_marker(home, &plan.path);
    }
}

fn plan_cleanup(path: &Path) -> Result<CleanupPlan> {
    let original_text = fs::read_to_string(path)
        .with_context(|| format!("读取会话索引失败，{}", path.display()))?;
    let candidates: Vec<_> = original_text
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            // 未知格式、重复键及未写完的行全部保留。
            let mut candidate = serde_json::from_str::<CleanupCandidate>(line).ok()?;
            candidate.id = candidate.id.trim().to_owned();
            if candidate.id.is_empty() || candidate.updated_at.trim().is_empty() {
                return None;
            }
            candidate.source_line_index = index;
            Some(candidate)
        })
        .collect();
    Ok(CleanupPlan {
        path: path.to_path_buf(),
        original_text,
        scanned_entries: candidates.len(),
        candidates,
    })
}

fn filtered_index_text(plan: &CleanupPlan) -> String {
    let mut next = String::with_capacity(plan.original_text.len());
    let mut remove = plan
        .candidates
        .iter()
        .map(|candidate| candidate.source_line_index)
        .peekable();
    for (index, segment) in plan.original_text.split_inclusive('\n').enumerate() {
        if remove.next_if_eq(&index).is_none() {
            next.push_str(segment);
        }
    }
    next
}

fn create_backup(home: &Path, plan: &CleanupPlan, removed_entries: usize) -> Result<PathBuf> {
    let backup_root = home.join("backups_state/provider-sync");
    let backup_dir = crate::fs_util::unique_timestamp_dir(&backup_root);
    fs::create_dir_all(&backup_dir)?;
    fs::write(
        backup_dir.join("session_index.jsonl"),
        plan.original_text.as_bytes(),
    )?;
    fs::write(
        backup_dir.join("metadata.json"),
        serde_json::to_vec_pretty(&json!({
            "version": 1,
            "namespace": "codey-provider-sync-session-index-cleanup",
            "codexHome": home.to_string_lossy(),
            "createdAtMs": timestamp_millis(),
            "snapshotSha256": crate::fs_util::sha256_hex(plan.original_text.as_bytes()),
            "prunedSessionIndexEntries": removed_entries,
            "candidates": plan.candidates.iter().map(|candidate| json!({
                "id": candidate.id,
                "threadName": candidate.thread_name,
                "updatedAt": candidate.updated_at,
            })).collect::<Vec<_>>(),
            "managedBy": MANAGED_BY,
        }))?,
    )?;
    Ok(backup_dir)
}

fn prune_backups(home: &Path) -> Result<()> {
    let root = home.join("backups_state/provider-sync");
    if !root.exists() {
        return Ok(());
    }
    // Only directories carrying our metadata are managed; the sort key is the
    // millisecond timestamp in the directory name (suffix ignored).
    crate::fs_util::prune_dirs(&root, BACKUP_KEEP_COUNT, |path| {
        let bytes = fs::read(path.join("metadata.json")).ok()?;
        let metadata = serde_json::from_slice::<Value>(&bytes).ok()?;
        if metadata.get("managedBy").and_then(Value::as_str) != Some(MANAGED_BY) {
            return None;
        }
        let name = path.file_name()?.to_str()?;
        let digits = name.split('-').next()?;
        digits.parse::<u128>().ok()
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_line(id: &str, name: &str) -> String {
        serde_json::to_string(&json!({
            "id": id,
            "thread_name": name,
            "updated_at": "2026-07-20T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn cleanup_prunes_only_exact_orphans_and_creates_a_backup() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let sessions = home.join("sessions/2026/07");
        let sqlite = home.join("sqlite");
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&sqlite).unwrap();
        fs::write(
            sessions.join("rollout-live.jsonl"),
            serde_json::to_string(&json!({
                "type": "session_meta",
                "payload": {"id": "rollout-live", "model_provider": "openai"}
            }))
            .unwrap(),
        )
        .unwrap();
        let db = Connection::open(sqlite.join("codex.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE local_thread_catalog (thread_id TEXT);\
             INSERT INTO local_thread_catalog VALUES ('database-live');",
        )
        .unwrap();
        drop(db);

        let original = [
            index_line("orphan", "ghost"),
            index_line("rollout-live", "rollout"),
            index_line("database-live", "database"),
            serde_json::to_string(&json!({
                "id": "unknown-shape",
                "thread_name": "keep",
                "updated_at": "2026-07-20T00:00:00Z",
                "source": "cloud",
            }))
            .unwrap(),
            "not-json".to_string(),
        ]
        .join("\n")
            + "\n";
        fs::write(home.join("session_index.jsonl"), &original).unwrap();

        let report = cleanup(home).unwrap();
        assert_eq!(report.scanned_entries, 3);
        assert_eq!(report.pruned_entries, 1);
        assert!(report.live_threads >= 2);
        let updated = fs::read_to_string(home.join("session_index.jsonl")).unwrap();
        assert!(!updated.contains("\"id\":\"orphan\""));
        assert!(updated.contains("\"id\":\"rollout-live\""));
        assert!(updated.contains("\"id\":\"database-live\""));
        assert!(updated.contains("\"id\":\"unknown-shape\""));
        assert!(updated.contains("not-json"));

        let backup = PathBuf::from(report.backup_dir.unwrap());
        assert_eq!(
            fs::read_to_string(backup.join("session_index.jsonl")).unwrap(),
            original
        );
        let metadata: Value =
            serde_json::from_slice(&fs::read(backup.join("metadata.json")).unwrap()).unwrap();
        assert_eq!(metadata["managedBy"], MANAGED_BY);
        assert_eq!(metadata["prunedSessionIndexEntries"], 1);

        let second = cleanup(home).unwrap();
        assert_eq!(second.pruned_entries, 0);
        assert!(second.backup_dir.is_none());
    }

    #[test]
    fn filtering_uses_planned_line_identity_and_preserves_original_endings() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("session_index.jsonl");
        let removable = index_line("same-id", "remove");
        let retained = index_line("same-id", "keep");
        let unknown_shape = serde_json::to_string(&json!({
            "id": "same-id",
            "thread_name": "unknown",
            "updated_at": "2026-07-20T00:00:00Z",
            "source": "cloud",
        }))
        .unwrap();
        let original = format!("{removable}\r\n{retained}\n{unknown_shape}\nnot-json");
        fs::write(&path, &original).unwrap();

        let mut plan = plan_cleanup(&path).unwrap();
        plan.candidates
            .retain(|candidate| candidate.thread_name == "remove");
        let filtered = filtered_index_text(&plan);
        let removed = plan.candidates.len();
        assert_eq!(removed, 1);
        assert_eq!(filtered, format!("{retained}\n{unknown_shape}\nnot-json"));
    }

    #[test]
    fn cleanup_defers_when_no_authoritative_sources_are_available() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::create_dir_all(home.join("sqlite")).unwrap();
        let original = format!(
            "{}\n{}\n",
            index_line("history-one", "first"),
            index_line("history-two", "second")
        );
        let index_path = home.join("session_index.jsonl");
        fs::write(&index_path, &original).unwrap();

        let report = cleanup(home).unwrap();

        assert_eq!(report.scanned_entries, 2);
        assert_eq!(report.pruned_entries, 0);
        assert!(report.backup_dir.is_none());
        assert_eq!(fs::read_to_string(index_path).unwrap(), original);
        assert!(!cleanup_marker_path(home).exists());
    }

    #[test]
    fn cleanup_preserves_history_when_catalog_cannot_confirm_any_indexed_thread() {
        for catalog_has_unrelated_thread in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path();
            let sqlite = home.join("sqlite");
            fs::create_dir_all(&sqlite).unwrap();
            let db = Connection::open(sqlite.join("codex.db")).unwrap();
            db.execute("CREATE TABLE local_thread_catalog (thread_id TEXT)", [])
                .unwrap();
            if catalog_has_unrelated_thread {
                db.execute(
                    "INSERT INTO local_thread_catalog VALUES ('other-thread')",
                    [],
                )
                .unwrap();
            }
            drop(db);
            // A newer or externally located state database need not be among
            // the known paths. An old catalog must not invalidate this history.
            let newer = Connection::open(home.join("state_6.sqlite")).unwrap();
            newer
                .execute_batch(
                    "CREATE TABLE threads (id TEXT); INSERT INTO threads VALUES ('history-one');",
                )
                .unwrap();
            drop(newer);
            let original = format!(
                "{}\n{}\n",
                index_line("history-one", "first"),
                index_line("history-two", "second")
            );
            let index = home.join("session_index.jsonl");
            fs::write(&index, &original).unwrap();

            let report = cleanup(home).unwrap();

            assert_eq!(report.pruned_entries, 0);
            assert!(report.backup_dir.is_none());
            assert_eq!(fs::read_to_string(&index).unwrap(), original);
            assert!(!cleanup_marker_path(home).exists());
        }
    }

    #[test]
    fn a_known_catalog_hit_must_not_erase_threads_referenced_by_another_database() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        for (database, id) in [
            ("state_5.sqlite", "known"),
            (".codex-global-state.sqlite", "restored"),
        ] {
            let db = Connection::open(home.join(database)).unwrap();
            db.execute("CREATE TABLE threads(id TEXT PRIMARY KEY)", [])
                .unwrap();
            db.execute("INSERT INTO threads VALUES (?1)", [id]).unwrap();
        }
        let path = home.join("session_index.jsonl");
        let live = format!(
            "{}\n{}\n",
            index_line("known", "first"),
            index_line("restored", "second")
        );
        fs::write(&path, format!("{live}{}\n", index_line("gone", "third"))).unwrap();
        let report = cleanup(home).unwrap();
        assert_eq!(report.live_threads, 2);
        assert_eq!(report.pruned_entries, 1);
        assert_eq!(fs::read_to_string(path).unwrap(), live);
    }

    #[test]
    fn cleanup_aborts_if_another_writer_appends_after_planning() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let path = home.join("session_index.jsonl");
        fs::write(&path, format!("{}\n", index_line("target", "remove"))).unwrap();
        let plan = plan_cleanup(&path).unwrap();
        let appended = format!(
            "{}{}\n",
            plan.original_text,
            index_line("new-thread", "keep")
        );
        fs::write(&path, &appended).unwrap();

        assert!(apply_cleanup_plan(home, plan, 0).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), appended);
    }

    #[test]
    fn restored_rollout_with_nonstandard_suffix_keeps_its_header_identity() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("sessions");
        fs::create_dir(&dir).unwrap();
        let copy = "019eacb3-52e5-7b92-bf68-1108f0b4154d";
        let live = "019eacb3-52e5-7b92-bf68-1108f0b4154e";
        fs::write(
            dir.join(format!("rollout-{copy}_backup.jsonl")),
            json!({"type":"session_meta","payload":{"id":"real"}}).to_string(),
        )
        .unwrap();
        fs::write(dir.join(format!("rollout-{live}.jsonl")), "{}").unwrap();
        let index = home.path().join("session_index.jsonl");
        let text = format!(
            "{}\n{}\n",
            index_line(live, "known"),
            index_line("real", "restored")
        );
        fs::write(&index, &text).unwrap();
        assert_eq!(cleanup(home.path()).unwrap().pruned_entries, 0);
        assert_eq!(fs::read_to_string(index).unwrap(), text);
    }

    #[test]
    fn startup_preserves_parent_segment_and_compressed_sessions() {
        let home = tempfile::tempdir().unwrap();
        let parent = "019eacb3-52e5-7b92-bf68-1108f0b4154c";
        let part = "019eacb3-52e5-7b92-bf68-1108f0b4154d";
        let archive = "019eacb3-52e5-7b92-bf68-1108f0b4154e";
        let database = "019eacb3-52e5-7b92-bf68-1108f0b4154f";
        let db = Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute("CREATE TABLE threads(id TEXT PRIMARY KEY)", [])
            .unwrap();
        db.execute(
            "INSERT INTO threads VALUES(?1)",
            [database.to_ascii_uppercase()],
        )
        .unwrap();
        db.execute("INSERT INTO threads VALUES('Restored-ID')", [])
            .unwrap();
        let active = home.path().join("sessions");
        let archived = home.path().join("archived_sessions");
        fs::create_dir(&active).unwrap();
        fs::create_dir(&archived).unwrap();
        fs::write(
            active.join(format!("rollout-2026-{parent}_{part}.jsonl")),
            "{}\n",
        )
        .unwrap();
        fs::write(
            archived.join(format!("rollout-2026-{archive}.jsonl.zst")),
            [1, 2, 3],
        )
        .unwrap();
        let index = home.path().join("session_index.jsonl");
        let keep = [
            index_line(&parent.to_ascii_uppercase(), "parent"),
            index_line(part, "part"),
            index_line(archive, "archive"),
            index_line(database, "database"),
            index_line("Restored-ID", "saved"),
        ]
        .join("\n");
        fs::write(
            &index,
            format!("{keep}\n{}\n", index_line("unused", "deleted")),
        )
        .unwrap();
        let report = cleanup(home.path()).unwrap();
        assert_eq!(report.pruned_entries, 1);
        assert_eq!(fs::read_to_string(index).unwrap(), format!("{keep}\n"));
    }

    #[test]
    fn rollout_filename_uuid_is_considered_live() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let sessions = home.join("archived_sessions");
        fs::create_dir_all(&sessions).unwrap();
        let id = "019eacb3-52e5-7b92-bf68-1108f0b4154c";
        fs::write(
            sessions.join(format!("rollout-2026-07-20T00-00-00-{id}.jsonl")),
            "{}\n",
        )
        .unwrap();
        fs::write(
            home.join("session_index.jsonl"),
            format!("{}\n", index_line(id, "filename-live")),
        )
        .unwrap();

        let report = cleanup(home).unwrap();
        assert_eq!(report.pruned_entries, 0);
        assert!(report.backup_dir.is_none());
    }

    #[test]
    fn unchanged_index_defers_cleanup_until_its_signature_changes() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let sqlite = home.join("sqlite");
        fs::create_dir_all(&sqlite).unwrap();
        let database = sqlite.join("codex.db");
        let db = Connection::open(&database).unwrap();
        db.execute_batch(
            "CREATE TABLE local_thread_catalog (thread_id TEXT);\
             INSERT INTO local_thread_catalog VALUES ('temporarily-live');",
        )
        .unwrap();
        drop(db);
        let index = format!("{}\n", index_line("temporarily-live", "kept"));
        let index_path = home.join("session_index.jsonl");
        fs::write(&index_path, &index).unwrap();

        assert_eq!(cleanup(home).unwrap().pruned_entries, 0);
        assert!(cleanup_marker_path(home).exists());
        let db = Connection::open(&database).unwrap();
        db.execute("DELETE FROM local_thread_catalog", []).unwrap();
        drop(db);

        // The accepted gate semantics intentionally defer external-reference
        // changes while the legacy index itself is unchanged.
        assert_eq!(cleanup(home).unwrap().pruned_entries, 0);
        assert_eq!(fs::read_to_string(&index_path).unwrap(), index);

        fs::write(&index_path, format!("{index}\n")).unwrap();
        // A changed index triggers discovery, but an empty catalog cannot
        // prove that the last historical thread should be removed.
        assert_eq!(cleanup(home).unwrap().pruned_entries, 0);
        assert_eq!(
            fs::read_to_string(index_path).unwrap(),
            format!("{index}\n")
        );
    }

    #[test]
    fn sqlite_candidate_probe_accepts_large_id_sets() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("state_5.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute("CREATE TABLE messages (session_id TEXT)", [])
            .unwrap();
        db.execute(
            "INSERT INTO messages (session_id) VALUES (?1)",
            ["candidate-1001"],
        )
        .unwrap();
        drop(db);
        let index = temp.path().join("session_index.jsonl");
        let candidates = (0..=1_001)
            .map(|n| index_line(&format!("candidate-{n}"), "entry"))
            .collect::<Vec<_>>();
        fs::write(&index, candidates.join("\n")).unwrap();
        let report = cleanup(temp.path()).unwrap();
        assert_eq!(report.live_threads, 1);
        assert_eq!(report.pruned_entries, 1_001);
        assert_eq!(fs::read_to_string(index).unwrap(), candidates[1_001]);
    }
}
