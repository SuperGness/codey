//! Codex 桌面应用（Electron）的渲染缓存、产物预览环境、系统网络缓存、崩溃报告与旧日志。

use std::fs;
use std::path::{Path, PathBuf};

use super::extra_scopes::{
    APP_LOG_IDLE, ParentSpec, TreeChild, existing, list_children, push_tree_group,
};
use super::scanner::ScanCollector;
use super::{CancelFlag, CleanupCategory, CleanupGroupKind, StorageCleanupRoots};
use crate::fs_util::is_symlink_or_reparse_point;

/// Chromium 可随时重建的缓存目录名；Cookie、本地存储、IndexedDB 等用户数据不在其中。
const CHROMIUM_CACHE_DIRS: [&str; 16] = [
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GraphiteDawnCache",
    "GrShaderCache",
    "ShaderCache",
    "component_crx_cache",
    "extensions_crx_cache",
    "Service Worker/CacheStorage",
    "Service Worker/ScriptCache",
    "Shared Dictionary/cache",
    "WebStorage",
    "blob_storage",
    "storage-cache",
];

#[derive(Clone, Debug, Default)]
pub(crate) struct DefaultCodexAppDirs {
    pub data_dir: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub bundle_cache_dir: Option<PathBuf>,
    pub logs_dir: Option<PathBuf>,
}

fn real_dir(path: PathBuf) -> Option<PathBuf> {
    fs::symlink_metadata(&path)
        .ok()
        .filter(|meta| meta.is_dir() && !is_symlink_or_reparse_point(meta))
        .map(|_| path)
}

fn is_electron_profile(dir: &Path) -> bool {
    fs::symlink_metadata(dir)
        .ok()
        .is_some_and(|meta| meta.is_dir() && !is_symlink_or_reparse_point(&meta))
        && fs::symlink_metadata(dir.join("Local State"))
            .ok()
            .is_some_and(|meta| meta.is_file() && !is_symlink_or_reparse_point(&meta))
}

/// 当前平台上 Codex 桌面应用的数据目录、系统缓存目录与日志目录。
pub(crate) fn default_codex_app_dirs() -> DefaultCodexAppDirs {
    let Some(base) = directories::BaseDirs::new() else {
        return DefaultCodexAppDirs::default();
    };
    #[cfg(target_os = "macos")]
    {
        let data_dir = Some(base.data_dir().join("Codex")).filter(|dir| is_electron_profile(dir));
        let cache_dir = real_dir(base.home_dir().join("Library/Caches/Codex"));
        let bundle_cache_dir = real_dir(base.home_dir().join("Library/Caches/com.openai.codex"));
        let logs_dir = real_dir(base.home_dir().join("Library/Logs/com.openai.codex"));
        DefaultCodexAppDirs {
            data_dir,
            cache_dir,
            bundle_cache_dir,
            logs_dir,
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let data_dir = Some(base.config_dir().join("Codex")).filter(|dir| is_electron_profile(dir));
        let cache_dir = real_dir(base.cache_dir().join("Codex"))
            .filter(|dir| data_dir.as_ref() != Some(dir));
        let logs_dir = data_dir.as_ref().and_then(|data| real_dir(data.join("logs")));
        DefaultCodexAppDirs {
            data_dir,
            cache_dir,
            bundle_cache_dir: None,
            logs_dir,
        }
    }
    #[cfg(windows)]
    {
        let data_dir = Some(base.config_dir().join("Codex")).filter(|dir| is_electron_profile(dir));
        let cache_dir = real_dir(base.data_local_dir().join("Codex")).filter(|dir| {
            data_dir.as_ref() != Some(dir) && !chromium_cache_dirs(dir).is_empty()
        });
        let logs_dir = data_dir.as_ref().and_then(|data| real_dir(data.join("logs")));
        DefaultCodexAppDirs {
            data_dir,
            cache_dir,
            bundle_cache_dir: None,
            logs_dir,
        }
    }
}

fn chromium_cache_dirs(profile_root: &Path) -> Vec<PathBuf> {
    let mut containers = vec![
        profile_root.to_path_buf(),
        profile_root.join("Default"),
        profile_root.join("codex-browser-app"),
        profile_root.join("codex-browser-app/Default"),
    ];
    containers.extend(list_children(
        &profile_root.join("Default/Partitions"),
        |_| true,
    ));
    containers.extend(list_children(
        &profile_root.join("codex-browser-app/Default/Partitions"),
        |_| true,
    ));
    let mut dirs: Vec<PathBuf> = containers
        .iter()
        .flat_map(|dir| CHROMIUM_CACHE_DIRS.iter().map(move |name| dir.join(name)))
        .filter(|path| {
            fs::symlink_metadata(path)
                .ok()
                .is_some_and(|meta| meta.is_dir() && !is_symlink_or_reparse_point(&meta))
        })
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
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
            "应用数据目录内的渲染缓存",
            data,
            chromium_cache_dirs(data),
            "个目录",
            None,
        ));
        children.push(TreeChild::new(
            "artifact-runtime",
            "产物预览运行环境",
            data,
            list_children(&data.join("artifact-sessions/runtime-generations"), |_| true),
            "个目录",
            None,
        ));
        let mut crash_and_metrics = list_children(&data.join("Crashpad/completed"), |_| true);
        crash_and_metrics.extend(list_children(&data.join("Crashpad/pending"), |_| true));
        crash_and_metrics.extend(list_children(&data.join("Crashpad/new"), |_| true));
        crash_and_metrics.extend(list_children(&data.join("sentry"), |_| true));
        crash_and_metrics.extend(list_children(data, |name| {
            name == "BrowserMetrics" || name.starts_with("BrowserMetrics-")
        }));
        children.push(TreeChild::new(
            "crash-reports",
            "崩溃报告与运行指标缓存",
            data,
            crash_and_metrics,
            "项",
            None,
        ));
    }
    if let Some(cache_dir) = &roots.codex_app_cache_dir {
        children.push(TreeChild::new(
            "system-render-cache",
            "系统缓存目录内的渲染与脚本缓存",
            cache_dir,
            chromium_cache_dirs(cache_dir),
            "个目录",
            None,
        ));
    }
    if let Some(bundle_cache) = &roots.codex_bundle_cache_dir {
        children.push(TreeChild::new(
            "bundle-network-cache",
            "系统网络与更新缓存",
            bundle_cache,
            existing([
                bundle_cache.join("fsCachedData"),
                bundle_cache.join("Cache.db"),
                bundle_cache.join("Cache.db-wal"),
                bundle_cache.join("Cache.db-shm"),
                bundle_cache.join("org.sparkle-project.Sparkle"),
            ]),
            "项",
            None,
        ));
    }
    if let Some(logs) = &roots.codex_app_logs_dir {
        let log_root = roots
            .codex_app_data_dir
            .as_ref()
            .filter(|data| logs.starts_with(data))
            .unwrap_or(logs);
        children.push(TreeChild::new(
            "old-logs",
            "7 天前的应用日志",
            log_root,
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
                .or(roots.codex_app_cache_dir.as_ref())
                .map(|dir| format!("Codex 应用目录（{}）", dir.display()))
                .unwrap_or_else(|| "Codex 应用日志与缓存目录".to_string()),
            basis: "Codex 桌面应用的渲染与脚本缓存、产物预览运行环境、系统网络缓存、崩溃报告和 7 天前的日志",
            impact: "Codex 会按需重建缓存和产物运行环境，下次启动或预览可能稍慢；建议先退出 Codex 再清理",
        },
        children,
        cancel,
    );
}
