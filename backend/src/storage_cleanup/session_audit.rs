//! 会话正文只读核对。预览和执行都按文件名与正文头部的所有会话 ID 检查登记状态。
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Result;
use serde_json::Value;

use super::codex_threads::{registered_database_ids, session_index_ids};
use crate::session_sources::{
    SESSION_DIRS, rollout_thread_id_from_filename, uuids_in, visit_files,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OrphanRolloutRecord {
    pub session_id: String,
    pub related_ids: Vec<String>,
    pub project: Option<String>,
    pub last_active_ms: Option<u64>,
    pub file_path: PathBuf,
    pub archived: bool,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ReadonlySessionAudit {
    pub orphan_rollouts: Vec<OrphanRolloutRecord>,
    pub missing_rollout_index_entries: usize,
    pub linked_session_paths: Vec<PathBuf>,
    pub unreadable_headers: Vec<(PathBuf, String)>,
}

fn read_rollout_header_meta(path: &Path) -> Result<(Option<String>, Option<String>)> {
    use std::io::{BufRead, BufReader, Read};

    // session_meta 可能包含大段基础指令。读到上限仍未确认身份时，不能按无引用处理。
    const MAX_HEADER_BYTES: u64 = 1024 * 1024;
    const MAX_HEADER_LINES: usize = 16;

    let file = fs::File::open(path)?;
    let mut reader = BufReader::new(file).take(MAX_HEADER_BYTES + 1);
    let mut line = String::new();
    for _ in 0..MAX_HEADER_LINES {
        line.clear();
        let read = reader.read_line(&mut line)?;
        anyhow::ensure!(reader.limit() > 0, "会话头部超过 1 MiB，无法确认身份");
        if read == 0 {
            return Ok((None, None));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if record.get("type").and_then(Value::as_str) != Some("session_meta") {
            continue;
        }
        let payload = record.get("payload").and_then(Value::as_object);
        let field = |key| {
            payload?
                .get(key)?
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let id = field("id").or_else(|| field("session_id"));
        return Ok((id.map(str::to_owned), field("cwd").map(str::to_owned)));
    }
    anyhow::bail!("前 {MAX_HEADER_LINES} 行未找到会话头部，无法确认身份")
}

pub(super) fn inspect_sessions_readonly(
    home: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<ReadonlySessionAudit> {
    use std::sync::atomic::Ordering;
    let mut audit = ReadonlySessionAudit::default();
    let mut registered = registered_database_ids(home).map_err(anyhow::Error::msg)?;
    let index = session_index_ids(home).map_err(anyhow::Error::msg)?;
    // 缺失数按索引条目统计，重复行保持原有口径。
    let missing: Vec<_> = index
        .iter()
        .filter(|id| !registered.contains(*id))
        .cloned()
        .collect();
    registered.extend(index);
    let mut present = HashSet::new();
    for dirname in SESSION_DIRS {
        let root = home.join(dirname);
        let mut files = Vec::new();
        let links = visit_files(&root, Some(cancelled), |entry| {
            let filename = entry.file_name();
            let name = filename.to_string_lossy();
            if name.starts_with("rollout-") {
                if name.ends_with(".jsonl") {
                    files.push(entry.path());
                } else if name.ends_with(".jsonl.zst") {
                    present.extend(uuids_in(&name));
                }
            }
            Ok(())
        })?;
        audit.linked_session_paths.extend(links);
        files.sort_unstable();
        for path in files {
            if cancelled.load(Ordering::Relaxed) {
                return Ok(audit);
            }
            let name = path.file_name().unwrap().to_string_lossy();
            let mut related_ids = uuids_in(&name);
            present.extend(related_ids.iter().cloned());
            if related_ids.iter().any(|id| registered.contains(id)) {
                continue;
            }
            let (header_id, project) = match read_rollout_header_meta(&path) {
                Ok(meta) => meta,
                Err(error) => {
                    audit.unreadable_headers.push((path, error.to_string()));
                    continue;
                }
            };
            if let Some(id) = &header_id {
                let key = id.to_ascii_lowercase();
                present.insert(key.clone());
                if registered.contains(&key) {
                    continue;
                }
                if !related_ids.contains(&key) {
                    related_ids.push(key);
                }
            }
            let meta = fs::symlink_metadata(&path)?;
            audit.orphan_rollouts.push(OrphanRolloutRecord {
                session_id: rollout_thread_id_from_filename(&name)
                    .map(str::to_owned)
                    .or(header_id)
                    .unwrap_or_else(|| "未知会话标识".into()),
                related_ids,
                project,
                last_active_ms: meta
                    .modified()
                    .ok()
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                    .and_then(|duration| u64::try_from(duration.as_millis()).ok()),
                file_path: path,
                archived: dirname == "archived_sessions",
                size_bytes: meta.len(),
            });
        }
    }
    if audit.unreadable_headers.is_empty() && audit.linked_session_paths.is_empty() {
        audit.missing_rollout_index_entries =
            missing.iter().filter(|id| !present.contains(*id)).count();
    }
    Ok(audit)
}
