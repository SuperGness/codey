use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use semver::Version;
use serde::Deserialize;

use super::{StorageCleanupRoots, VerifiedFileTarget};
use crate::fs_util::{
    FileFingerprint, ensure_managed_non_symlink_path, is_symlink_or_reparse_point,
};
use crate::update_helper::{current_unix_timestamp, read_update_install_report_at};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredPendingDeviceUpdate {
    version: String,
    #[serde(default)]
    status: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct ProtectedUpdateEntry {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub reason: String,
    /// 只因版本或命名规则受保护、用户确认后可以删除；正在下载、安装或被占用时为 false。
    pub overridable: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct UpdatesScanOutcome {
    pub cleanable_files: Vec<VerifiedFileTarget>,
    pub cleanable_version_dirs: Vec<PathBuf>,
    pub protected_entries: Vec<ProtectedUpdateEntry>,
}

#[derive(Clone, Debug)]
pub(super) enum SingleUpdateDeleteResult {
    Cleaned(u64),
    Skipped(String),
    Failed(String),
}

fn is_known_installer_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".zip")
        || lower.ends_with(".dmg")
        || lower.ends_with(".exe")
        || lower.ends_with(".msi")
        || lower.ends_with(".pkg")
        || lower.ends_with(".tar.gz")
}

fn is_known_update_companion_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".approval.json")
        || lower == "install-codey-update.log"
        || (lower.starts_with("install-codey-update-helper-") && lower.ends_with(".exe"))
}

fn is_active_macos_installer_artifact(name: &str) -> bool {
    (name.starts_with(".install-codey-update-") && name.ends_with(".sh"))
        || name.starts_with(".codey-update-stage.")
}

fn is_download_temp_file(name: &str) -> bool {
    name.starts_with('.') && name.ends_with(".download") && name.len() > ".download".len() + 1
}

fn file_lock_or_share_busy(path: &Path) -> bool {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // 探测文件是否正被更新助手以只读共享或进程映像占用。
        options.share_mode(0);
    }
    match options.open(path) {
        Ok(file) => match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => {
                let _ = fs2::FileExt::unlock(&file);
                false
            }
            Err(_) => true,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            #[cfg(windows)]
            {
                const ERROR_SHARING_VIOLATION: i32 = 32;
                const ERROR_LOCK_VIOLATION: i32 = 33;
                const ERROR_ACCESS_DENIED: i32 = 5;
                matches!(
                    error.raw_os_error(),
                    Some(ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION | ERROR_ACCESS_DENIED)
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

struct ProtectedUpdateState {
    current_version: Option<Version>,
    protected_versions: HashMap<String, String>,
    installer_started_globally: bool,
}

use std::collections::HashMap;

fn collect_protected_update_state(roots: &StorageCleanupRoots) -> ProtectedUpdateState {
    let current_version = Version::parse(roots.current_version.trim_start_matches('v')).ok();
    let mut protected_versions = HashMap::<String, String>::new();
    let mut installer_started_globally = roots.shutting_down_for_update;

    if let Some(avail) = roots
        .available_update_version
        .as_deref()
        .map(|v| v.trim().trim_start_matches('v'))
        .filter(|v| !v.is_empty())
    {
        protected_versions.insert(
            avail.to_string(),
            "属于当前可用更新或授权回退的待安装版本".to_string(),
        );
    }

    let pending_path = roots.codey_config_dir.join("release-pending-update.json");
    if let Ok(meta) = fs::symlink_metadata(&pending_path)
        && meta.is_file()
        && !is_symlink_or_reparse_point(&meta)
        && let Ok(bytes) = fs::read(&pending_path)
        && let Ok(pending) = serde_json::from_slice::<StoredPendingDeviceUpdate>(&bytes)
    {
        let pending_ver = pending.version.trim().trim_start_matches('v').to_string();
        let already_installed_current = current_version
            .as_ref()
            .and_then(|cur| Version::parse(&pending_ver).ok().map(|pv| &pv == cur))
            .unwrap_or(false)
            && pending.status.as_deref() == Some("installed");
        if !pending_ver.is_empty() && !already_installed_current {
            let reason = match pending.status.as_deref() {
                None | Some("downloaded") => "更新包已下载，处于待安装状态",
                Some("failed") => "上次更新未完成，保留安装包供重试",
                _ => "更新回报状态尚未完成，保留对应安装包",
            };
            protected_versions
                .entry(pending_ver)
                .or_insert_with(|| reason.to_string());
        }
    }

    let report_path = roots.codey_config_dir.join("update-install-report.json");
    if let Ok(meta) = fs::symlink_metadata(&report_path)
        && meta.is_file()
        && !is_symlink_or_reparse_point(&meta)
        && let Some(report) = read_update_install_report_at(&report_path)
        && !report.is_stale(current_unix_timestamp())
    {
        let report_ver = report.version.trim().trim_start_matches('v').to_string();
        match report.status.as_str() {
            "started" => {
                installer_started_globally = true;
                if !report_ver.is_empty() {
                    protected_versions.insert(report_ver, "更新助手正在后台执行安装".to_string());
                }
            }
            "failed" | "unverified" => {
                let is_current = current_version
                    .as_ref()
                    .and_then(|cur| Version::parse(&report_ver).ok().map(|rv| &rv == cur))
                    .unwrap_or(false);
                if !report_ver.is_empty() && !is_current {
                    protected_versions
                        .entry(report_ver)
                        .or_insert_with(|| "上次安装未确认完成，保留安装包供重试".to_string());
                }
            }
            _ => {}
        }
    }

    ProtectedUpdateState {
        current_version,
        protected_versions,
        installer_started_globally,
    }
}

/// 手动删除受保护更新文件前的复核：安装或下载仍在进行时返回原因。
pub(super) fn update_activity_blocks(roots: &StorageCleanupRoots, path: &Path) -> Option<String> {
    if collect_protected_update_state(roots).installer_started_globally {
        return Some("更新安装正在进行中，已保留".to_string());
    }
    crate::commands::is_update_path_actively_downloading(path)
        .then(|| "该更新包正在下载中，已保留".to_string())
}

fn directory_size_non_symlink(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_symlink_or_reparse_point(&meta) {
            continue;
        }
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir() {
            total = total.saturating_add(directory_size_non_symlink(&entry.path()));
        }
    }
    total
}

pub(super) fn scan_updates_directory(
    roots: &StorageCleanupRoots,
    cancelled: &AtomicBool,
) -> std::io::Result<UpdatesScanOutcome> {
    let updates_dir = roots.codey_config_dir.join("updates");
    let mut outcome = UpdatesScanOutcome::default();

    match fs::symlink_metadata(&updates_dir) {
        Ok(meta) if is_symlink_or_reparse_point(&meta) => {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                path: updates_dir,
                size_bytes: 0,
                reason: "更新目录为符号链接，已拒绝跟随".to_string(),
                overridable: false,
            });
            return Ok(outcome);
        }
        Ok(meta) if !meta.is_dir() => {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                path: updates_dir,
                size_bytes: meta.len(),
                reason: "更新路径不是普通目录".to_string(),
                overridable: false,
            });
            return Ok(outcome);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(outcome),
        Err(error) => return Err(error),
    }

    let state = collect_protected_update_state(roots);
    let mut cleanable_dirs = HashSet::<PathBuf>::new();

    for entry in fs::read_dir(&updates_dir)? {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let entry = entry?;
        let path = entry.path();
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if is_symlink_or_reparse_point(&meta) {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                path,
                size_bytes: 0,
                reason: "包含符号链接或重解析点，已拒绝跟随".to_string(),
                overridable: false,
            });
            continue;
        }
        if meta.is_file() {
            if is_download_temp_file(&file_name) {
                if crate::commands::is_update_path_actively_downloading(&path)
                    || file_lock_or_share_busy(&path)
                {
                    outcome.protected_entries.push(ProtectedUpdateEntry {
                        path,
                        size_bytes: meta.len(),
                        reason: "更新安装包正在下载中".to_string(),
                        overridable: false,
                    });
                } else {
                    outcome.cleanable_files.push(VerifiedFileTarget {
                        path,
                        fingerprint: FileFingerprint::from_metadata(&meta),
                        base_key: None,
                    });
                }
            } else {
                outcome.protected_entries.push(ProtectedUpdateEntry {
                    path,
                    size_bytes: meta.len(),
                    reason: "无法确认为已知版本目录下的更新文件".to_string(),
                    overridable: true,
                });
            }
            continue;
        }
        if !meta.is_dir() {
            continue;
        }

        let Some(raw_ver) = file_name.strip_prefix('v') else {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                size_bytes: directory_size_non_symlink(&path),
                path,
                reason: "子目录命名不属于已知更新版本格式（vX.Y.Z）".to_string(),
                overridable: true,
            });
            continue;
        };
        let Ok(parsed_ver) = Version::parse(raw_ver) else {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                size_bytes: directory_size_non_symlink(&path),
                path,
                reason: "更新子目录版本号无法解析，保留原状".to_string(),
                overridable: true,
            });
            continue;
        };

        if state.installer_started_globally
            || crate::commands::is_update_path_actively_downloading(&path)
        {
            let reason = if state.installer_started_globally {
                "更新安装正在进行中，暂时锁定更新目录"
            } else {
                "该版本的更新包正在下载中"
            };
            outcome.protected_entries.push(ProtectedUpdateEntry {
                size_bytes: directory_size_non_symlink(&path),
                path,
                reason: reason.to_string(),
                overridable: false,
            });
            continue;
        }

        if let Some(reason) = state.protected_versions.get(raw_ver) {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                size_bytes: directory_size_non_symlink(&path),
                path,
                reason: reason.clone(),
                overridable: true,
            });
            continue;
        }

        let Some(current_ver) = &state.current_version else {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                size_bytes: directory_size_non_symlink(&path),
                path,
                reason: "当前运行版本无法解析，暂停清理更新安装包".to_string(),
                overridable: true,
            });
            continue;
        };

        if &parsed_ver > current_ver {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                size_bytes: directory_size_non_symlink(&path),
                path,
                reason: format!("高于当前版本 v{current_ver}，属于待安装的新版本更新包"),
                overridable: true,
            });
            continue;
        }

        let sub_entries: Vec<_> = fs::read_dir(&path)?.collect::<std::io::Result<Vec<_>>>()?;
        let mut dir_has_stage_artifact = false;
        for sub in &sub_entries {
            let sub_name = sub.file_name().to_string_lossy().into_owned();
            if is_active_macos_installer_artifact(&sub_name) {
                dir_has_stage_artifact = true;
                break;
            }
        }
        if dir_has_stage_artifact {
            outcome.protected_entries.push(ProtectedUpdateEntry {
                size_bytes: directory_size_non_symlink(&path),
                path,
                reason: "存在正在执行或待回收的安装暂存脚本".to_string(),
                overridable: false,
            });
            continue;
        }

        let mut any_cleanable_in_dir = false;
        for sub in sub_entries {
            if cancelled.load(Ordering::Relaxed) {
                break;
            }
            let sub_path = sub.path();
            let sub_name = sub.file_name().to_string_lossy().into_owned();
            let sub_meta = match fs::symlink_metadata(&sub_path) {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if is_symlink_or_reparse_point(&sub_meta) {
                outcome.protected_entries.push(ProtectedUpdateEntry {
                    path: sub_path,
                    size_bytes: 0,
                    reason: "更新目录内包含链接，已拒绝跟随".to_string(),
                    overridable: false,
                });
                continue;
            }
            if !sub_meta.is_file() {
                outcome.protected_entries.push(ProtectedUpdateEntry {
                    size_bytes: directory_size_non_symlink(&sub_path),
                    path: sub_path,
                    reason: "更新版本目录内包含未知子目录，保留原状".to_string(),
                    overridable: true,
                });
                continue;
            }
            if is_download_temp_file(&sub_name) {
                if crate::commands::is_update_path_actively_downloading(&sub_path)
                    || file_lock_or_share_busy(&sub_path)
                {
                    outcome.protected_entries.push(ProtectedUpdateEntry {
                        path: sub_path,
                        size_bytes: sub_meta.len(),
                        reason: "更新安装包正在下载中".to_string(),
                        overridable: false,
                    });
                } else {
                    any_cleanable_in_dir = true;
                    outcome.cleanable_files.push(VerifiedFileTarget {
                        path: sub_path,
                        fingerprint: FileFingerprint::from_metadata(&sub_meta),
                        base_key: None,
                    });
                }
            } else if is_known_installer_file(&sub_name)
                || is_known_update_companion_file(&sub_name)
            {
                if file_lock_or_share_busy(&sub_path) {
                    outcome.protected_entries.push(ProtectedUpdateEntry {
                        path: sub_path,
                        size_bytes: sub_meta.len(),
                        reason: "更新文件正在被安装器或外部进程占用".to_string(),
                        overridable: false,
                    });
                } else {
                    any_cleanable_in_dir = true;
                    outcome.cleanable_files.push(VerifiedFileTarget {
                        path: sub_path,
                        fingerprint: FileFingerprint::from_metadata(&sub_meta),
                        base_key: None,
                    });
                }
            } else {
                outcome.protected_entries.push(ProtectedUpdateEntry {
                    path: sub_path,
                    size_bytes: sub_meta.len(),
                    reason: "不属于已知更新安装包或伴随文件，保留原状".to_string(),
                    overridable: true,
                });
            }
        }
        if any_cleanable_in_dir {
            cleanable_dirs.insert(path);
        }
    }

    outcome.cleanable_files.sort_by(|a, b| a.path.cmp(&b.path));
    outcome.protected_entries.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut dirs: Vec<_> = cleanable_dirs.into_iter().collect();
    dirs.sort();
    outcome.cleanable_version_dirs = dirs;
    Ok(outcome)
}

pub(super) fn delete_verified_update_file(
    roots: &StorageCleanupRoots,
    target: &VerifiedFileTarget,
) -> SingleUpdateDeleteResult {
    let updates_dir = roots.codey_config_dir.join("updates");
    let state = collect_protected_update_state(roots);
    if state.installer_started_globally {
        return SingleUpdateDeleteResult::Skipped("更新安装已开始，跳过删除安装包".to_string());
    }
    if crate::commands::is_update_path_actively_downloading(&target.path) {
        return SingleUpdateDeleteResult::Skipped("该暂存文件正在重新下载".to_string());
    }
    if let Some(parent) = target.path.parent() {
        if crate::commands::is_update_path_actively_downloading(parent) {
            return SingleUpdateDeleteResult::Skipped("所属版本目录正在下载更新".to_string());
        }
        if parent != updates_dir
            && let Some(dir_name) = parent.file_name().and_then(|n| n.to_str())
            && let Some(raw_ver) = dir_name.strip_prefix('v')
        {
            if let Some(reason) = state.protected_versions.get(raw_ver) {
                return SingleUpdateDeleteResult::Skipped(reason.clone());
            }
            if let (Ok(parsed), Some(cur)) = (Version::parse(raw_ver), &state.current_version)
                && &parsed > cur
            {
                return SingleUpdateDeleteResult::Skipped(
                    "该版本现已成为高于当前版本的待安装包".to_string(),
                );
            }
        }
    }

    let meta = match ensure_managed_non_symlink_path(&roots.codey_config_dir, &target.path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SingleUpdateDeleteResult::Skipped("文件已不存在".to_string());
        }
        Err(error) => {
            return SingleUpdateDeleteResult::Skipped(format!("路径核验未通过：{error}"));
        }
    };
    if !meta.is_file() {
        return SingleUpdateDeleteResult::Skipped("目标已不再是普通文件".to_string());
    }
    if FileFingerprint::from_metadata(&meta) != target.fingerprint {
        return SingleUpdateDeleteResult::Skipped("扫描后更新文件已被替换或修改".to_string());
    }
    if file_lock_or_share_busy(&target.path) {
        return SingleUpdateDeleteResult::Skipped("文件正被占用，无法安全删除".to_string());
    }
    match fs::remove_file(&target.path) {
        Ok(()) => SingleUpdateDeleteResult::Cleaned(meta.len()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            SingleUpdateDeleteResult::Skipped("文件已不存在".to_string())
        }
        Err(error) => SingleUpdateDeleteResult::Failed(format!(
            "删除更新文件 {} 失败：{error}",
            target.path.display()
        )),
    }
}

pub(super) fn try_remove_empty_version_dirs(roots: &StorageCleanupRoots, version_dirs: &[PathBuf]) {
    let updates_dir = roots.codey_config_dir.join("updates");
    for dir in version_dirs {
        if dir.parent() != Some(updates_dir.as_path()) {
            continue;
        }
        if let Ok(meta) = ensure_managed_non_symlink_path(&roots.codey_config_dir, dir)
            && meta.is_dir()
        {
            let _ = fs::remove_dir(dir);
        }
    }
}
