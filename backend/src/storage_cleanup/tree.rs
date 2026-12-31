//! 受管目录内文件树的只读收集与复核删除：从不跟随链接，删除前逐个文件比对扫描指纹。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::{CancelFlag, TreeTarget};
use crate::fs_util::{
    FileFingerprint, ensure_managed_non_symlink_path, is_symlink_or_reparse_point,
};

/// 单个目标最多登记的文件与目录数量，超出时视为异常目录不纳入清理。
const MAX_TREE_ENTRIES: usize = 200_000;

pub(super) struct TreeScan {
    pub target: TreeTarget,
    /// 最近一次文件写入时间；目录内没有文件时取目录自身的修改时间。
    pub newest_modified: Option<SystemTime>,
}

pub(super) enum TreeScanError {
    Missing,
    Cancelled,
    Rejected(String),
}

fn newer(current: Option<SystemTime>, meta: &fs::Metadata) -> Option<SystemTime> {
    match (current, meta.modified().ok()) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// `allow_link_leaves` 为 true 时，目录内的符号链接作为普通条目登记，删除时只移除链接本身。
pub(super) fn collect_tree(
    root: &Path,
    path: &Path,
    cancel: &CancelFlag,
    allow_link_leaves: bool,
) -> Result<TreeScan, TreeScanError> {
    let meta = match ensure_managed_non_symlink_path(root, path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(TreeScanError::Missing);
        }
        Err(error) => return Err(TreeScanError::Rejected(format!("路径核验未通过：{error}"))),
    };
    if meta.is_file() {
        return Ok(TreeScan {
            target: TreeTarget {
                path: path.to_path_buf(),
                is_dir: false,
                guard_lock: None,
                files: vec![(path.to_path_buf(), FileFingerprint::from_metadata(&meta))],
                dirs: Vec::new(),
                size_bytes: meta.len(),
            },
            newest_modified: meta.modified().ok(),
        });
    }
    if !meta.is_dir() {
        return Err(TreeScanError::Rejected("不是普通文件或目录".to_string()));
    }

    let mut newest_file = None;
    let mut newest_dir = newer(None, &meta);
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut size_bytes = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(TreeScanError::Cancelled);
        }
        let entries = fs::read_dir(&dir).map_err(|error| {
            TreeScanError::Rejected(format!("无法读取 {}：{error}", dir.display()))
        })?;
        for entry in entries {
            let entry = entry
                .map_err(|error| TreeScanError::Rejected(format!("无法读取目录项：{error}")))?;
            let child = entry.path();
            let child_meta = fs::symlink_metadata(&child).map_err(|error| {
                TreeScanError::Rejected(format!("无法读取 {}：{error}", child.display()))
            })?;
            if is_symlink_or_reparse_point(&child_meta)
                && allow_link_leaves
                && !child_meta.is_dir()
                && !crate::fs_util::is_directory_symlink(&child_meta)
            {
                newest_file = newer(newest_file, &child_meta);
                files.push((child, FileFingerprint::from_metadata(&child_meta)));
                continue;
            }
            if is_symlink_or_reparse_point(&child_meta) {
                return Err(TreeScanError::Rejected(format!(
                    "目录内包含链接 {}，已拒绝跟随",
                    child.display()
                )));
            }
            if child_meta.is_dir() {
                newest_dir = newer(newest_dir, &child_meta);
                dirs.push(child.clone());
                stack.push(child);
            } else if child_meta.is_file() {
                newest_file = newer(newest_file, &child_meta);
                size_bytes = size_bytes.saturating_add(child_meta.len());
                files.push((child, FileFingerprint::from_metadata(&child_meta)));
            } else {
                return Err(TreeScanError::Rejected(format!(
                    "目录内包含非普通文件 {}",
                    child.display()
                )));
            }
            if files.len() + dirs.len() > MAX_TREE_ENTRIES {
                return Err(TreeScanError::Rejected(
                    "目录内文件数量异常，未纳入清理".to_string(),
                ));
            }
        }
    }
    Ok(TreeScan {
        target: TreeTarget {
            path: path.to_path_buf(),
            is_dir: true,
            guard_lock: None,
            files,
            dirs,
            size_bytes,
        },
        newest_modified: newest_file.or(newest_dir),
    })
}

fn is_file_in_use_error(error: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        const ERROR_USER_MAPPED_FILE: i32 = 1224;
        matches!(
            error.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_USER_MAPPED_FILE)
        ) || crate::fs_util::file_lock_is_contended(error)
    }
    #[cfg(not(windows))]
    {
        error.kind() == std::io::ErrorKind::ResourceBusy
            || crate::fs_util::file_lock_is_contended(error)
    }
}

fn remove_verified_leaf(
    root: &Path,
    file: &Path,
    fingerprint: &FileFingerprint,
    outcome: &mut TreeDeleteOutcome,
) {
    let meta = match leaf_metadata(root, file) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(_) => {
            outcome.kept_files += 1;
            return;
        }
    };
    let is_link = is_symlink_or_reparse_point(&meta);
    if (!meta.is_file() && !is_link) || FileFingerprint::from_metadata(&meta) != *fingerprint {
        outcome.kept_files += 1;
        return;
    }
    #[cfg(windows)]
    let remove_result = crate::fs_util::remove_file_clearing_readonly(file, &meta, is_link);
    #[cfg(not(windows))]
    let remove_result = fs::remove_file(file);
    match remove_result {
        Ok(()) => {
            outcome.freed_bytes =
                outcome
                    .freed_bytes
                    .saturating_add(if is_link { 0 } else { meta.len() });
            outcome.removed_files += 1;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) if is_file_in_use_error(&error) => {
            outcome.busy_files += 1;
        }
        Err(error) => {
            outcome.failed_files += 1;
            outcome
                .failure
                .get_or_insert_with(|| format!("删除 {} 失败：{error}", file.display()));
        }
    }
}

/// 父级逐层校验不含链接；叶子本身允许是链接（只读取链接自身的元数据）。
fn leaf_metadata(root: &Path, file: &Path) -> std::io::Result<fs::Metadata> {
    let parent = file
        .parent()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "路径缺少父目录"))?;
    let parent_meta = ensure_managed_non_symlink_path(root, parent)?;
    if !parent_meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "父路径不是目录",
        ));
    }
    fs::symlink_metadata(file)
}

/// 锁文件可以立即独占时返回句柄，表示持有它的进程已退出；被占用时返回原因。
pub(super) fn lock_if_released(lock: &Path) -> Result<Option<fs::File>, String> {
    let file = match fs::OpenOptions::new().read(true).write(true).open(lock) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("无法打开进程锁：{error}")),
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(error) if crate::fs_util::file_lock_is_contended(&error) => {
            Err("所属进程仍在运行，已保留".to_string())
        }
        Err(error) => Err(format!("无法检查进程锁：{error}")),
    }
}

#[derive(Debug, Default)]
pub(super) struct TreeDeleteOutcome {
    pub missing: bool,
    pub freed_bytes: u64,
    pub removed_files: usize,
    pub kept_files: usize,
    pub busy_files: usize,
    pub failed_files: usize,
    pub failure: Option<String>,
}

/// 复核并删除扫描时登记的文件；扫描后新增或变化的文件保留，目录只在清空后移除。
pub(super) fn delete_tree(root: &Path, target: &TreeTarget) -> Result<TreeDeleteOutcome, String> {
    let mut outcome = TreeDeleteOutcome::default();
    match ensure_managed_non_symlink_path(root, &target.path) {
        Ok(meta) if meta.is_dir() == target.is_dir => {}
        Ok(_) => return Err("扫描后路径类型已变化".to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            outcome.missing = true;
            return Ok(outcome);
        }
        Err(error) => return Err(format!("路径核验未通过：{error}")),
    }

    // 守护锁仍被占用说明所属进程还在运行，整个目标保留；持有句柄直到其余文件删除完毕，
    // 锁文件自身最后删除（Windows 不允许删除仍被打开的文件）。
    let mut guard = match &target.guard_lock {
        Some(lock) => lock_if_released(lock)?,
        None => None,
    };
    let (lock_files, other_files): (Vec<_>, Vec<_>) = target
        .files
        .iter()
        .partition(|(file, _)| target.guard_lock.as_deref() == Some(file.as_path()));
    for (file, fingerprint) in other_files.into_iter().chain(lock_files) {
        if target.guard_lock.as_deref() == Some(file.as_path()) {
            guard.take();
        }
        remove_verified_leaf(root, file, fingerprint, &mut outcome);
    }

    if target.is_dir {
        let mut dirs: Vec<&PathBuf> = target.dirs.iter().collect();
        dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
        dirs.push(&target.path);
        for dir in dirs {
            if ensure_managed_non_symlink_path(root, dir).is_ok_and(|meta| meta.is_dir()) {
                let _ = fs::remove_dir(dir);
            }
        }
    }
    Ok(outcome)
}
