//! Codex 桌面应用（Electron）的渲染缓存、崩溃报告与旧日志。

use std::fs;
use std::path::{Path, PathBuf};

use super::extra_scopes::{APP_LOG_IDLE, ParentSpec, TreeChild, list_children, push_tree_group};
use super::scanner::ScanCollector;
use super::{CancelFlag, CleanupCategory, CleanupGroupKind, StorageCleanupRoots};

/// Chromium 可随时重建的缓存目录名；Cookie、本地存储、IndexedDB 等用户数据不在其中。
const CHROMIUM_CACHE_DIRS: [&str; 9] = [
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GraphiteDawnCache",
    "GrShaderCache",
    "ShaderCache",
    "component_crx_cache",
];

fn is_electron_profile(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join("Local State")).is_ok_and(|meta| meta.is_file())
}

/// 当前平台上 Codex 桌面应用的数据目录与日志目录。
pub(crate) fn default_codex_app_dirs() -> (Option<PathBuf>, Option<PathBuf>) {
    let Some(base) = directories::BaseDirs::new() else {
        return (None, None);
    };
    #[cfg(target_os = "macos")]
    let (data, logs) = (
        base.data_dir().join("Codex"),
        Some(base.home_dir().join("Library/Logs/com.openai.codex")),
    );
    #[cfg(not(target_os = "macos"))]
    let (data, logs) = (base.config_dir().join("Codex"), None::<PathBuf>);
    (
        Some(data).filter(|dir| is_electron_profile(dir)),
        logs.filter(|dir| dir.is_dir()),
    )
}

fn chromium_cache_dirs(profile_root: &Path) -> Vec<PathBuf> {
    let mut containers = vec![profile_root.to_path_buf(), profile_root.join("Default")];
    containers.extend(list_children(
        &profile_root.join("Default/Partitions"),
        |_| true,
    ));
    containers
        .iter()
        .flat_map(|dir| CHROMIUM_CACHE_DIRS.iter().map(move |name| dir.join(name)))
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()))
        .collect()
}

/// 日志按 年/月/日 分目录存放，以日目录为单位清理，根部的散落日志文件逐个处理。
fn dated_log_entries(logs: &Path) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    for entry in list_children(logs, |_| true) {
        if entry.is_dir() {
            for month in list_children(&entry, |_| true)
                .into_iter()
                .filter(|p| p.is_dir())
            {
                entries.extend(list_children(&month, |_| true));
            }
        } else {
            entries.push(entry);
        }
    }
    entries
}

pub(super) fn scan_codex_app_cache(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let mut children = Vec::new();
    if let Some(data) = &roots.codex_app_data_dir {
        children.push(TreeChild::new(
            "render-cache",
            "渲染与组件缓存",
            data,
            chromium_cache_dirs(data),
            "个目录",
            None,
        ));
        children.push(TreeChild::new(
            "crash-reports",
            "已处理的崩溃报告",
            data,
            list_children(&data.join("Crashpad/completed"), |_| true),
            "个文件",
            None,
        ));
    }
    if let Some(logs) = &roots.codex_app_logs_dir {
        children.push(TreeChild::new(
            "old-logs",
            "7 天前的应用日志",
            logs,
            dated_log_entries(logs),
            "项",
            Some(APP_LOG_IDLE),
        ));
    }
    if children.is_empty() {
        return;
    }
    push_tree_group(
        c,
        ParentSpec {
            id: "codex-app-cache",
            group: CleanupGroupKind::Manual,
            category: CleanupCategory::CodexAppCache,
            title: "Codex 应用缓存与旧日志",
            source_label: roots
                .codex_app_data_dir
                .as_ref()
                .map(|dir| format!("Codex 应用数据目录（{}）", dir.display()))
                .unwrap_or_else(|| "Codex 应用日志目录".to_string()),
            basis: "Codex 桌面应用的渲染缓存、组件下载缓存、已处理的崩溃报告和 7 天前的日志",
            impact: "Codex 会按需重建缓存，下次启动可能稍慢；建议先退出 Codex 再清理",
        },
        children,
        cancel,
    );
}
