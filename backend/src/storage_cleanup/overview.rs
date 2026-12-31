//! 空间占用概览：只读统计受管根目录下每个顶层条目的大小，不跟随链接。

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Component, Path, PathBuf};

use super::{
    CancelFlag, StorageCleanupRoots, StorageOverviewEntry, StorageOverviewRoot, UnscannedScope,
};
use crate::fs_util::{is_symlink_or_reparse_point, same_managed_dir};

const MAX_OVERVIEW_ENTRIES: usize = 16;
const SQLITE_SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

#[derive(Default)]
struct Measure {
    size_bytes: u64,
    file_count: u64,
    incomplete: bool,
}

fn measure(path: &Path, meta: &fs::Metadata, cancel: &CancelFlag) -> Option<Measure> {
    let mut measure = Measure::default();
    if !meta.is_dir() {
        if meta.is_file() {
            measure.size_bytes = meta.len();
            measure.file_count = 1;
        }
        return Some(measure);
    }
    let mut stack = vec![path.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            measure.incomplete = true;
            continue;
        };
        for entry in entries {
            visited += 1;
            if visited.is_multiple_of(512) && cancel.is_cancelled() {
                return None;
            }
            let Ok(entry) = entry else {
                measure.incomplete = true;
                continue;
            };
            let Ok(child_meta) = fs::symlink_metadata(entry.path()) else {
                measure.incomplete = true;
                continue;
            };
            if is_symlink_or_reparse_point(&child_meta) {
                continue;
            }
            if child_meta.is_dir() {
                stack.push(entry.path());
            } else if child_meta.is_file() {
                measure.size_bytes = measure.size_bytes.saturating_add(child_meta.len());
                measure.file_count += 1;
            }
        }
    }
    Some(measure)
}

/// SQLite 的 WAL/SHM/journal 附属文件并入主库条目展示。
fn sqlite_base_name(name: &str) -> Option<&str> {
    SQLITE_SIDECAR_SUFFIXES.iter().find_map(|suffix| {
        let base = name.strip_suffix(suffix)?;
        [".sqlite", ".sqlite3", ".db"]
            .iter()
            .any(|ext| base.ends_with(ext))
            .then_some(base)
    })
}

fn describe(root_id: &str, name: &str) -> Option<&'static str> {
    let stem = name.trim_end_matches(".bak");
    let starts = |prefix: &str| stem.starts_with(prefix);
    let text = match root_id {
        "codex-home" => match stem {
            "sessions" => "会话正文",
            "archived_sessions" => "归档会话正文",
            "sqlite" => "Codex 数据库目录",
            "plugins" => "已安装的 Codex 插件",
            "computer-use" => "Computer Use 组件",
            "cache" => "Codex 远端目录缓存",
            ".tmp" | "tmp" => "Codex 临时文件",
            "backups_state" => "Codex 与 Codey 维护备份",
            "backups" => "Codex 备份",
            "attachments" => "对话附件",
            "generated_images" => "生成的图片",
            "worktrees" => "Codex 工作树",
            "skills" => "Skills",
            "rules" => "规则",
            "prompts" => "自定义提示词",
            "plans" => "计划文件",
            "memories" => "记忆",
            "browser" => "浏览器组件数据",
            "vendor_imports" => "官方精选 Skills 缓存",
            "ambient-suggestions" => "环境建议缓存",
            "dictation-history" => "语音听写历史",
            "visualizations" => "可视化产物",
            "process_manager" => "进程管理记录",
            "node_repl" => "Node REPL 状态",
            "rollout-migrations" => "会话迁移记录",
            ".codey-message-delete-tombstones-v1" => "消息删除墓碑记录",
            "hooks.json" => "Codex Hook 配置",
            "model-catalogs" | "models_cache.json" => "模型目录缓存",
            "codey-session-models" => "Codey 会话模型记录",
            "codey-subagent-gate-v3" => "Codey 子代理状态",
            "shell_snapshots" => "Shell 快照",
            "session_index.jsonl" => "会话索引",
            "config.toml" => "Codex 配置",
            "auth.json" => "登录凭据",
            "history.jsonl" => "输入历史",
            ".codex-global-state.sqlite" | ".codex-global-state.json" => "Codex 全局状态",
            _ if starts("thread_history_") => "Codex 线程历史数据库",
            _ if starts("state_") => "Codex 状态数据库",
            _ if starts("logs_") => "Codex 日志数据库",
            _ if starts("goals_") || starts("memories_") || starts("queue_") => "Codex 数据库",
            _ if starts("config.toml.") => "Codex 配置备份",
            _ => return None,
        },
        "codey-config" => match stem {
            "updates" => "Codey 更新安装包",
            "codex-backups" => "启动配置备份",
            "session-backups" => "旧版会话删除备份",
            "workflow.sqlite" => "旧版工作流数据库",
            "workflow-artifacts" => "旧版工作流产物",
            "message-delete-backups" => "旧版消息删除备份",
            "global-provider-backups" => "旧版全局供应商备份",
            "official-accounts" => "官方账号",
            "codex-constraints" => "Codex 约束配置",
            "codex-extensions" => "Codex 扩展配置",
            "notification-outbox.sqlite3" => "通知发送队列",
            "webhook-notifications.json" => "通知渠道配置",
            _ if starts("config.json") => "Codey 配置",
            _ => return None,
        },
        "codex-app" | "codex-app-cache" | "codex-bundle-cache" => match stem {
            "artifact-sessions" => "产物运行环境",
            "Default" => "浏览器配置与缓存",
            "Cache" | "Code Cache" => "渲染与脚本缓存",
            "codex-browser-app" => "内置浏览器组件数据",
            "component_crx_cache" | "extensions_crx_cache" => "组件下载缓存",
            "GraphiteDawnCache" | "GPUCache" | "DawnWebGPUCache" | "DawnGraphiteCache" => {
                "渲染缓存"
            }
            "WidevineCdm" | "WasmTtsEngine" => "浏览器组件",
            "Crashpad" => "崩溃报告",
            "sentry" => "错误上报缓存",
            "storage-cache" => "存储缓存",
            "fsCachedData" | "Cache.db" => "系统网络缓存",
            "org.sparkle-project.Sparkle" => "应用更新缓存",
            _ if starts("BrowserMetrics") => "运行指标缓存",
            _ => return None,
        },
        "codey-runtime" => "Codex 运行副本",
        "codey-state" => match stem {
            "renderer-patch-cache" => "页面补丁缓存",
            "route-requests.sqlite3" => "本地请求日志",
            "codey-plugins" => "Codey 插件",
            "plugin-log-terminals" => "插件日志终端",
            "cli-wrapper" => "Codex 命令行包装",
            "codey-errors.log" => "Codey 错误日志",
            "updates" => "旧版更新安装包",
            "backups" => "旧版会话备份",
            "calls.sqlite3" => "旧版调用记录",
            _ if starts("codex-plus.log") => "旧版运行日志",
            _ if starts("codey.log") => "Codey 诊断日志",
            _ => return None,
        },
        "codey-legacy" => match stem {
            "desktop.sqlite" => "早期桌面端数据库",
            "desktop-device-id" => "早期设备标识",
            _ => return None,
        },
        _ => return None,
    };
    Some(text)
}

fn scan_root(
    id: &str,
    label: &str,
    root: &Path,
    cancel: &CancelFlag,
    unscanned: &mut Vec<UnscannedScope>,
) -> Option<Option<StorageOverviewRoot>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(None),
        Err(error) => {
            unscanned.push(UnscannedScope {
                scope: format!("{label}空间统计"),
                path: root.display().to_string(),
                reason: format!("无法读取目录：{error}"),
            });
            return Some(None);
        }
    };

    let mut grouped = BTreeMap::<String, (StorageOverviewEntry, bool)>::new();
    let mut incomplete = false;
    for entry in entries {
        if cancel.is_cancelled() {
            return None;
        }
        let Ok(entry) = entry else {
            incomplete = true;
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == ".DS_Store" {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            incomplete = true;
            continue;
        };
        if is_symlink_or_reparse_point(&meta) {
            continue;
        }
        let measured = measure(&path, &meta, cancel)?;
        incomplete |= measured.incomplete;
        let key = sqlite_base_name(&name).unwrap_or(&name).to_string();
        let slot = grouped.entry(key.clone()).or_insert_with(|| {
            (
                StorageOverviewEntry {
                    name: key.clone(),
                    path: root.join(&key).display().to_string(),
                    size_bytes: 0,
                    file_count: 0,
                    is_dir: false,
                    description: describe(id, &key).map(str::to_string),
                    cleanable_bytes: 0,
                    members: Vec::new(),
                },
                false,
            )
        });
        slot.0.size_bytes = slot.0.size_bytes.saturating_add(measured.size_bytes);
        slot.0.file_count += measured.file_count;
        slot.0.members.push(path);
        if key == name {
            slot.0.is_dir = meta.is_dir();
            slot.1 = true;
        }
    }

    let mut entries: Vec<StorageOverviewEntry> = grouped
        .into_values()
        .map(|(mut entry, has_base)| {
            if !has_base && let Some(first) = entry.members.first() {
                // 只剩附属文件时按实际文件名展示，保证查看位置可用。
                entry.path = first.display().to_string();
                entry.name = first
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or(entry.name);
            }
            entry
        })
        .collect();
    entries.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    let total_bytes = entries
        .iter()
        .fold(0u64, |sum, entry| sum.saturating_add(entry.size_bytes));
    let (other_entries_count, other_entries_bytes) = entries
        .get(MAX_OVERVIEW_ENTRIES..)
        .map(|rest| {
            (
                rest.len(),
                rest.iter()
                    .fold(0u64, |sum, entry| sum.saturating_add(entry.size_bytes)),
            )
        })
        .unwrap_or_default();
    entries.truncate(MAX_OVERVIEW_ENTRIES);

    Some(Some(StorageOverviewRoot {
        id: id.to_string(),
        label: label.to_string(),
        path: root.display().to_string(),
        total_bytes,
        cleanable_bytes: 0,
        entries,
        other_entries_count,
        other_entries_bytes,
        incomplete,
    }))
}

pub(super) fn scan_storage_overview(
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) -> (Vec<StorageOverviewRoot>, Vec<UnscannedScope>) {
    let mut result = Vec::new();
    let mut unscanned = Vec::new();
    let mut seen = Vec::<&PathBuf>::new();
    let candidates = [
        ("codex-home", "Codex 数据目录", Some(&roots.codex_home)),
        (
            "codey-config",
            "Codey 配置目录",
            Some(&roots.codey_config_dir),
        ),
        (
            "codey-state",
            "Codey 状态目录",
            Some(&roots.codey_state_dir),
        ),
        (
            "codey-runtime",
            "Codex 运行副本目录",
            roots.codey_runtime_dir.as_ref(),
        ),
        (
            "codex-app",
            "Codex 应用数据目录",
            roots.codex_app_data_dir.as_ref(),
        ),
        (
            "codex-app-cache",
            "Codex 应用缓存目录",
            roots.codex_app_cache_dir.as_ref(),
        ),
        (
            "codex-bundle-cache",
            "Codex 系统缓存目录",
            roots.codex_bundle_cache_dir.as_ref(),
        ),
        (
            "codex-app-logs",
            "Codex 应用日志目录",
            roots.codex_app_logs_dir.as_ref(),
        ),
        (
            "codey-legacy",
            "早期 Codey 遗留目录",
            roots.legacy_codey_dir.as_ref(),
        ),
    ];
    let active_paths: Vec<(&PathBuf, Option<PathBuf>)> = candidates
        .iter()
        .filter_map(|(_, _, root)| root.map(|path| (path, fs::canonicalize(path).ok())))
        .collect();
    for (id, label, root) in candidates {
        let Some(root) = root else {
            continue;
        };
        let canon_root = fs::canonicalize(root).ok();
        let nested_in_other = active_paths.iter().any(|(other, canon_other)| {
            if *other == root || same_managed_dir(other, root) {
                return false;
            }
            if root.starts_with(other) {
                return true;
            }
            matches!((&canon_root, canon_other), (Some(cr), Some(co)) if cr != co && cr.starts_with(co))
        });
        if seen.iter().any(|existing| same_managed_dir(existing, root)) || nested_in_other {
            continue;
        }
        seen.push(root);
        match scan_root(id, label, root, cancel, &mut unscanned) {
            Some(Some(root)) => result.push(root),
            Some(None) => {}
            None => return (Vec::new(), Vec::new()),
        }
    }
    (result, unscanned)
}

/// 只索引概览中展示的路径。每个节点可以对应多个根目录或条目。
#[derive(Default)]
struct OverviewPrefixes<'a> {
    children: HashMap<Component<'a>, Self>,
    targets: Vec<usize>,
}

impl<'a> OverviewPrefixes<'a> {
    fn insert(&mut self, path: &'a Path, target: usize) {
        let mut node = self;
        for component in path.components() {
            node = node.children.entry(component).or_default();
        }
        node.targets.push(target);
    }

    #[cfg(unix)]
    fn common_prefix(&self) -> (PathBuf, &Self) {
        let mut prefix = PathBuf::new();
        let mut node = self;
        while node.targets.is_empty()
            && node.children.len() == 1
            && let Some((component, next)) = node.children.iter().next()
        {
            prefix.push(component);
            node = next;
        }
        (prefix, node)
    }
}

/// 把可清理条目的完整路径归属到概览条目，用于标出每个条目中可以释放的部分。
pub(super) fn attribute_cleanable_bytes(
    overview: &mut [StorageOverviewRoot],
    footprint: &[(PathBuf, u64)],
) {
    // 只有一两行时直接核对更省时，也避免为空清单建立索引。
    if footprint.len() <= 2 || overview.is_empty() {
        let sum = |members: &[PathBuf]| {
            footprint
                .iter()
                .filter(|(path, _)| members.iter().any(|member| path.starts_with(member)))
                .fold(0u64, |sum, (_, size)| sum.saturating_add(*size))
        };
        for root in overview {
            root.cleanable_bytes = sum(&[PathBuf::from(&root.path)]).min(root.total_bytes);
            for entry in &mut root.entries {
                entry.cleanable_bytes = sum(&entry.members).min(entry.size_bytes);
            }
        }
        return;
    }

    let mut prefixes = OverviewPrefixes::default();
    let mut targets = Vec::new();
    for root in overview {
        prefixes.insert(Path::new(&root.path), targets.len());
        root.cleanable_bytes = 0;
        targets.push((&mut root.cleanable_bytes, root.total_bytes, None));
        for entry in &mut root.entries {
            for member in &entry.members {
                prefixes.insert(member, targets.len());
            }
            entry.cleanable_bytes = 0;
            targets.push((&mut entry.cleanable_bytes, entry.size_bytes, None));
        }
    }

    #[cfg(unix)]
    let (common, branch) = prefixes.common_prefix();
    for (row, (path, size)) in footprint.iter().enumerate() {
        let mut node = &prefixes;
        let mut parts = path.components();
        // Unix 下可一次跳过完全一致的公共目录。保留分隔符，让 components 处理 ./ 和重复斜杠。
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            if !common.as_os_str().is_empty()
                && let Some(tail) = path
                    .as_os_str()
                    .as_bytes()
                    .strip_prefix(common.as_os_str().as_bytes())
                && tail.first() == Some(&b'/')
            {
                node = branch;
                parts = Path::new(std::ffi::OsStr::from_bytes(tail)).components();
                parts.next();
            }
        }
        loop {
            for &target in &node.targets {
                let (bytes, limit, last_row) = &mut targets[target];
                // 同一条目中的多个成员可能互相包含。相同路径的不同行仍需逐行累计。
                if *last_row != Some(row) {
                    **bytes = bytes.saturating_add(*size).min(*limit);
                    *last_row = Some(row);
                }
            }
            if node.children.is_empty() {
                break;
            }
            let Some(part) = parts.next() else { break };
            let Some(child) = node.children.get(&part) else {
                break;
            };
            node = child;
        }
    }
}
