//! 会话目录和数据库的只读发现。允许用户把整个 Codex 主目录迁到其他位置，不进入其下的链接。
use crate::fs_util::is_symlink_or_reparse_point;
use anyhow::{Context, Result};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(crate) const SESSION_DIRS: [&str; 2] = ["sessions", "archived_sessions"];

/// 只读预览列出跳过的链接。需要证明会话不存在的操作必须检查返回值。
pub(crate) fn visit_files(
    root: &Path,
    cancelled: Option<&AtomicBool>,
    mut visit: impl FnMut(&fs::DirEntry) -> Result<()>,
) -> Result<Vec<PathBuf>> {
    let mut links = Vec::new();
    match fs::symlink_metadata(root) {
        Ok(meta) if is_symlink_or_reparse_point(&meta) => return Ok(vec![root.to_path_buf()]),
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(links),
        Err(error) => {
            return Err(error).with_context(|| format!("读取会话目录属性失败，{}", root.display()));
        }
    }
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in
            fs::read_dir(&dir).with_context(|| format!("扫描会话目录失败，{}", dir.display()))?
        {
            if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Ok(links);
            }
            let entry = entry.with_context(|| format!("读取会话目录项失败，{}", dir.display()))?;
            let kind = entry
                .file_type()
                .with_context(|| format!("读取会话文件类型失败，{}", entry.path().display()))?;
            #[cfg(windows)]
            let linked = is_symlink_or_reparse_point(&entry.metadata()?);
            #[cfg(not(windows))]
            let linked = kind.is_symlink();
            if linked {
                links.push(entry.path());
            } else if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                visit(&entry)?;
            }
        }
    }
    Ok(links)
}

pub(crate) fn visit_all_files(
    home: &Path,
    mut visit: impl FnMut(&fs::DirEntry) -> Result<()>,
) -> Result<()> {
    for dirname in SESSION_DIRS {
        let links = visit_files(&home.join(dirname), None, &mut visit)?;
        if let Some(link) = links.first() {
            anyhow::bail!("会话目录包含链接，无法完整核对会话，{}", link.display());
        }
    }
    Ok(())
}

pub(crate) fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// 一个文件名可能同时包含父子会话 ID。扫描长附件正文时只在连字符前八字节尝试匹配。
pub(crate) fn uuids_in(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut cursor = 0;
    for (dash, _) in text.match_indices('-') {
        if dash < cursor + 8 {
            continue;
        }
        let start = dash - 8;
        if let Some(id) = text.get(start..start + 36)
            && is_uuid(id)
        {
            found.push(id.to_ascii_lowercase());
            cursor = start + 36;
        }
    }
    found
}

pub(crate) fn rollout_thread_id_from_filename(name: &str) -> Option<&str> {
    let stem = name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
    let candidate = stem.get(stem.len().checked_sub(36)?..)?;
    is_uuid(candidate).then_some(candidate)
}

/// 非标准恢复副本的文件名可能另含 UUID，还需核对正文中的会话 ID。
pub(crate) fn file_session_ids(entry: &fs::DirEntry, name: &str) -> Result<Vec<String>> {
    let mut ids = uuids_in(name);
    if !name.starts_with("rollout-")
        || !name.ends_with(".jsonl")
        || rollout_thread_id_from_filename(name).is_some()
    {
        return Ok(ids);
    }
    let path = entry.path();
    let file =
        fs::File::open(&path).with_context(|| format!("打开会话失败，{}", path.display()))?;
    for line in BufReader::new(file).lines() {
        let line = line.with_context(|| format!("读取会话失败，{}", path.display()))?;
        let Ok(record) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if record["type"] == "session_meta"
            && let Some(id) = record["payload"]["id"]
                .as_str()
                .or_else(|| record["payload"]["session_id"].as_str())
            && !id.trim().is_empty()
        {
            ids.push(id.trim().to_ascii_lowercase());
        }
    }
    Ok(ids)
}

fn is_database_file(name: &str) -> bool {
    name == ".codex-global-state.sqlite"
        || ((name.ends_with(".sqlite") || name.ends_with(".sqlite3") || name.ends_with(".db"))
            && !name.starts_with('.'))
}

/// Codex 数据目录根部与 `sqlite/` 子目录中的数据库文件。
pub(crate) fn codex_database_files(codex_home: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let sqlite = codex_home.join("sqlite");
    match fs::symlink_metadata(&sqlite) {
        Ok(meta) if is_symlink_or_reparse_point(&meta) => {
            return Err(format!(
                "数据库目录为链接，无法核对会话，{}",
                sqlite.display()
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "读取数据库目录属性失败，{}，{error}",
                sqlite.display()
            ));
        }
    }
    for dir in [codex_home.to_path_buf(), sqlite] {
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("无法扫描数据库目录 {}：{error}", dir.display())),
        };
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("读取数据库目录 {} 失败：{error}", dir.display()))?;
            if !is_database_file(&entry.file_name().to_string_lossy()) {
                continue;
            }
            let kind = entry
                .file_type()
                .map_err(|error| format!("无法核对数据库 {}：{error}", entry.path().display()))?;
            if kind.is_symlink() {
                return Err(format!(
                    "数据库为链接，无法核对会话：{}",
                    entry.path().display()
                ));
            }
            if kind.is_file() {
                files.push(entry.path());
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

pub(crate) const SESSION_REFERENCE_COLUMNS: &[(&str, &str)] = &[
    ("threads", "id"),
    ("local_thread_catalog", "thread_id"),
    ("automation_runs", "thread_id"),
    ("inbox_items", "thread_id"),
    ("sessions", "id"),
    ("messages", "session_id"),
    ("thread_dynamic_tools", "thread_id"),
    ("thread_goals", "thread_id"),
    ("thread_spawn_edges", "parent_thread_id"),
    ("thread_spawn_edges", "child_thread_id"),
    ("stage1_outputs", "thread_id"),
    ("agent_job_items", "assigned_thread_id"),
];
