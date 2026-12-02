//! 旧版本遗留数据、已删除会话残留、Codex 运行临时文件、数据库空闲空间、
//! 诊断日志历史副本与 Codex 可重建缓存的扫描。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::codex_threads::{
    KnownThreads, MIN_COMPACT_BYTES, codex_database_files, inspect_orphan_history,
    reclaimable_bytes, uuids_in,
};
use super::scanner::{ProtectedDetail, ScanCollector, path_detail, summarize_details_basis};
use super::tree::{TreeScanError, collect_tree, lock_if_released};
use super::{
    CancelFlag, CleanupCategory, CleanupGroupKind, CleanupScanItem, CleanupSubItem, ForceGuard,
    SnapshotTargetAction, StorageCleanupRoots, TreeTarget,
};
use crate::fs_util::FileFingerprint;

/// 遗留数据最近一次写入距今不足该时长时，可能仍有其他 Codey 版本在使用，不纳入清理。
const LEGACY_IDLE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// 运行时临时文件与会话附属文件在该时长内仍可能属于进行中的任务。
const RUNTIME_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const APP_LOG_IDLE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const LEGACY_PROVIDER_SYNC_NAMESPACE: &str = "provider-sync";
const LEGACY_PROVIDER_SYNC_MANAGER: &str = "Codey provider sync";

pub(super) struct ParentSpec {
    pub id: &'static str,
    pub group: CleanupGroupKind,
    pub category: CleanupCategory,
    pub title: &'static str,
    pub source_label: String,
    pub basis: &'static str,
    pub impact: &'static str,
}

pub(super) struct TreeChild {
    pub key: &'static str,
    pub title: &'static str,
    pub root: PathBuf,
    pub paths: Vec<PathBuf>,
    pub unit: &'static str,
    pub min_idle: Option<Duration>,
    pub lock_file: Option<PathBuf>,
    /// 目录内表示进程存活的锁文件名；能独占时视为已退出，不再要求空闲时长。
    pub guard_lock_name: Option<&'static str>,
    pub allow_link_leaves: bool,
}

impl TreeChild {
    pub(super) fn new(
        key: &'static str,
        title: &'static str,
        root: &Path,
        paths: Vec<PathBuf>,
        unit: &'static str,
        min_idle: Option<Duration>,
    ) -> Self {
        Self {
            key,
            title,
            root: root.to_path_buf(),
            paths,
            unit,
            min_idle,
            lock_file: None,
            guard_lock_name: None,
            allow_link_leaves: false,
        }
    }
}

/// 已确定清理目标的子项：子项展示信息、内联路径与快照动作。
pub(super) struct ResolvedChild {
    pub sub_item: CleanupSubItem,
    pub details: Vec<super::CleanupPathDetail>,
    pub action_title: String,
    pub action: SnapshotTargetAction,
}

fn is_idle(newest: Option<SystemTime>, min_idle: Option<Duration>, now: SystemTime) -> bool {
    let Some(min_idle) = min_idle else {
        return true;
    };
    newest
        .and_then(|time| now.duration_since(time).ok())
        .is_some_and(|age| age >= min_idle)
}

fn common_parent(paths: &[PathBuf]) -> Option<PathBuf> {
    match paths {
        [] => None,
        [only] => Some(only.clone()),
        [first, rest @ ..] => {
            let parent = first.parent()?;
            rest.iter()
                .all(|path| path.parent() == Some(parent))
                .then(|| parent.to_path_buf())
        }
    }
}

fn idle_note(min_idle: Option<Duration>) -> String {
    match min_idle {
        Some(idle) if idle == LEGACY_IDLE => {
            "最近 30 天内仍有写入，可能仍被其他 Codey 版本使用".to_string()
        }
        _ => "最近仍有写入，可能正在使用".to_string(),
    }
}

/// 收集子项的目录树目标；不满足条件的路径记入受保护明细。取消时返回 `Err(())`。
pub(super) fn resolve_tree_child(
    parent: &ParentSpec,
    child: TreeChild,
    cancel: &CancelFlag,
    protected: &mut Vec<ProtectedDetail>,
) -> Result<Option<ResolvedChild>, ()> {
    let now = SystemTime::now();
    let mut targets = Vec::<TreeTarget>::new();
    for path in &child.paths {
        if cancel.is_cancelled() {
            return Err(());
        }
        let guard_lock = child
            .guard_lock_name
            .map(|name| path.join(name))
            .filter(|lock| fs::symlink_metadata(lock).is_ok_and(|meta| meta.is_file()));
        let process_exited = match &guard_lock {
            Some(lock) => match lock_if_released(lock) {
                Ok(_) => true,
                Err(_) => continue,
            },
            None => false,
        };
        match collect_tree(&child.root, path, cancel, child.allow_link_leaves) {
            Ok(mut scan)
                if process_exited || is_idle(scan.newest_modified, child.min_idle, now) =>
            {
                scan.target.guard_lock = guard_lock;
                targets.push(scan.target);
            }
            // 只有遗留数据的空闲时长不足才值得提示；运行时文件与日志稍后自然满足条件。
            Ok(scan) if child.min_idle == Some(LEGACY_IDLE) => {
                protected.push(ProtectedDetail::forceable(
                    path_detail(
                        path,
                        scan.target.size_bytes,
                        Some(idle_note(child.min_idle)),
                    ),
                    &child.root,
                    ForceGuard::None,
                ));
            }
            Ok(_) => {}
            Err(TreeScanError::Missing) => {}
            Err(TreeScanError::Cancelled) => return Err(()),
            Err(TreeScanError::Rejected(reason)) => {
                protected.push(ProtectedDetail::locked(path_detail(path, 0, Some(reason))));
            }
        }
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let child_id = format!("{}:{}", parent.id, child.key);
    let size_bytes = targets
        .iter()
        .fold(0u64, |sum, target| sum.saturating_add(target.size_bytes));
    let target_paths: Vec<PathBuf> = targets.iter().map(|target| target.path.clone()).collect();
    let details = targets
        .iter()
        .map(|target| {
            path_detail(
                &target.path,
                target.size_bytes,
                Some(child.title.to_string()),
            )
        })
        .collect();
    Ok(Some(ResolvedChild {
        sub_item: CleanupSubItem {
            id: child_id,
            title: child.title.to_string(),
            path: common_parent(&target_paths)
                .unwrap_or_else(|| child.root.clone())
                .display()
                .to_string(),
            count: targets.len(),
            count_unit: child.unit,
            size_bytes,
            created_at_ms: None,
        },
        details,
        action_title: format!("{} · {}", parent.title, child.title),
        action: SnapshotTargetAction::ManagedTrees {
            root: child.root,
            targets,
            lock_file: child.lock_file,
        },
    }))
}

/// 把子项汇总为一个可整体或逐项勾选的父级条目，不满足条件的路径汇总为受保护条目。
pub(super) fn push_group(
    c: &mut ScanCollector,
    parent: ParentSpec,
    mut children: Vec<ResolvedChild>,
    protected: Vec<ProtectedDetail>,
    cancel: &CancelFlag,
) {
    if !children.is_empty() {
        children.sort_by(|a, b| {
            b.sub_item
                .size_bytes
                .cmp(&a.sub_item.size_bytes)
                .then_with(|| a.sub_item.id.cmp(&b.sub_item.id))
        });
        let mut child_ids = Vec::new();
        let mut details = Vec::new();
        let mut sub_items = Vec::new();
        for child in children {
            c.push_action(
                &child.sub_item.id,
                child.action_title,
                parent.category,
                child.action,
            );
            child_ids.push(child.sub_item.id.clone());
            details.extend(child.details);
            sub_items.push(child.sub_item);
        }
        let mut item = CleanupScanItem::new(
            parent.id,
            parent.group,
            parent.category,
            parent.title,
            parent.source_label.clone(),
            parent.basis,
            parent.impact,
        )
        .with_details(details, "项");
        item.count = sub_items.len();
        item.children = sub_items;
        c.push(item);
        c.push_action(
            parent.id,
            parent.title,
            parent.category,
            SnapshotTargetAction::Group { child_ids },
        );
    }

    if !protected.is_empty() {
        let basis = summarize_details_basis(&protected, "暂不满足清理条件", "项");
        c.push_protected(
            CleanupScanItem::new(
                format!("protected:{}", parent.id),
                CleanupGroupKind::Protected,
                CleanupCategory::ProtectedResource,
                format!("暂不清理的{}", parent.title),
                parent.source_label,
                basis,
                "包含链接的路径始终保留；其余内容确认后可手动删除",
            ),
            protected,
            "项",
            cancel,
            |_| {},
        );
    }
}

/// 逐个解析目录树子项并汇总；扫描被取消时不产生任何条目。
pub(super) fn push_tree_group(
    c: &mut ScanCollector,
    parent: ParentSpec,
    children: Vec<TreeChild>,
    cancel: &CancelFlag,
) {
    let mut protected = Vec::new();
    let mut resolved = Vec::new();
    for child in children {
        match resolve_tree_child(&parent, child, cancel, &mut protected) {
            Ok(Some(child)) => resolved.push(child),
            Ok(None) => {}
            Err(()) => return,
        }
    }
    push_group(c, parent, resolved, protected, cancel);
}

pub(super) fn existing(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter(|path| fs::symlink_metadata(path).is_ok())
        .collect()
}

pub(super) fn list_children(dir: &Path, keep: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| keep(&entry.file_name().to_string_lossy()))
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    paths
}

/// 早期供应商同步功能留下的数据库备份：只认 metadata 命名空间为旧版 `provider-sync` 的目录，
/// 当前会话索引清理写入的备份（另有命名空间）继续由其自身的保留策略管理。
fn legacy_provider_sync_backups(codex_home: &Path) -> Vec<PathBuf> {
    list_children(&codex_home.join("backups_state/provider-sync"), |_| true)
        .into_iter()
        .filter(|dir| {
            crate::fs_util::read_bounded(&dir.join("metadata.json"), 1024 * 1024)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                .is_some_and(|meta| {
                    meta.get("namespace").and_then(serde_json::Value::as_str)
                        == Some(LEGACY_PROVIDER_SYNC_NAMESPACE)
                        && meta
                            .get("managedBy")
                            .and_then(serde_json::Value::as_str)
                            .is_none_or(|owner| owner == LEGACY_PROVIDER_SYNC_MANAGER)
                })
        })
        .collect()
}

pub(super) fn scan_legacy_residues(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let config = &roots.codey_config_dir;
    let codex = &roots.codex_home;
    let legacy = |key, title, root: &Path, paths, unit| {
        TreeChild::new(key, title, root, paths, unit, Some(LEGACY_IDLE))
    };
    let children = vec![
        legacy(
            "session-backups",
            "旧版会话删除备份",
            config,
            existing([config.join("session-backups")]),
            "个目录",
        ),
        legacy(
            "provider-sync-db",
            "旧版供应商同步数据库备份",
            codex,
            legacy_provider_sync_backups(codex),
            "份备份",
        ),
        legacy(
            "provider-sync-records",
            "旧版供应商同步记录",
            config,
            existing([
                config.join("provider-sync-rollout-headers-v1.json"),
                config.join("provider-sync-marker-v1.json"),
            ]),
            "个文件",
        ),
        legacy(
            "global-provider",
            "旧版全局供应商备份",
            codex,
            existing([codex.join("backups_state/codey-global-provider")]),
            "个目录",
        ),
        legacy(
            "codey-main",
            "旧版 Codey 启动注入文件",
            codex,
            existing([codex.join("codey-main")]),
            "个目录",
        ),
        legacy(
            "conversation-git",
            "旧版对话 Git 记录",
            codex,
            existing([codex.join("codey-conversation-git-v2")]),
            "个目录",
        ),
    ];
    push_tree_group(
        c,
        ParentSpec {
            id: "legacy-residues",
            group: CleanupGroupKind::Recommended,
            category: CleanupCategory::LegacyResidue,
            title: "旧版本遗留数据",
            source_label: "Codey 配置目录与 Codex 数据目录".to_string(),
            basis: "早期 Codey 版本创建、当前版本已不再读写的目录与文件，且最近 30 天没有任何写入",
            impact: "不影响当前功能；其中的旧备份无法再通过当前版本恢复",
        },
        children,
        cancel,
    );
}

/// 以会话 ID 命名、但会话已不存在的附属文件或目录。
fn orphan_session_paths(dir: &Path, known: &KnownThreads) -> Vec<PathBuf> {
    list_children(dir, |name| {
        let ids = uuids_in(name);
        !ids.is_empty() && name.len() <= 64 && ids.iter().all(|id| !known.contains(id))
    })
}

pub(super) fn scan_deleted_session_data(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let codex = &roots.codex_home;
    let known = match KnownThreads::load(codex) {
        Ok(known) if !known.is_empty() => known,
        Ok(_) => return,
        Err(reason) => return c.unscanned("已删除会话的残留数据", codex, reason),
    };
    let parent = ParentSpec {
        id: "deleted-sessions",
        group: CleanupGroupKind::Recommended,
        category: CleanupCategory::DeletedSessionData,
        title: "已删除会话的残留数据",
        source_label: format!("Codex 数据目录（{}）", codex.display()),
        basis: "会话 ID 已不在 Codex 会话表、桌面端会话列表、会话索引和任何会话正文中，无法再被打开",
        impact: "不影响现有会话；已删除会话遗留的历史记录、模型记录和计划文件一并移除",
    };

    let mut resolved = Vec::new();
    for db in codex_database_files(codex) {
        if cancel.is_cancelled() {
            return;
        }
        let name = db
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !name.starts_with("thread_history_") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&db) else {
            continue;
        };
        let history = match inspect_orphan_history(&db, &known) {
            Ok(history) => history,
            Err(error) => {
                c.unscanned("Codex 线程历史库", &db, format!("无法读取：{error}"));
                continue;
            }
        };
        if history.thread_ids.is_empty() {
            continue;
        }
        let count = history.thread_ids.len();
        resolved.push(ResolvedChild {
            sub_item: CleanupSubItem {
                id: format!("deleted-sessions:history:{name}"),
                title: "线程历史中的已删除会话".to_string(),
                path: db.display().to_string(),
                count,
                count_unit: "个会话",
                size_bytes: history.estimated_bytes,
                created_at_ms: None,
            },
            details: vec![path_detail(
                &db,
                history.estimated_bytes,
                Some(format!(
                    "{count} 个已删除会话的历史记录，删除后回收数据库空间"
                )),
            )],
            action_title: format!("{} · 线程历史", parent.title),
            action: SnapshotTargetAction::OrphanThreadHistory {
                db,
                identity: FileFingerprint::from_metadata(&meta),
                thread_ids: history.thread_ids,
            },
        });
    }

    let mut protected = Vec::new();
    for child in [
        TreeChild::new(
            "session-models",
            "Codey 会话模型记录",
            codex,
            orphan_session_paths(&codex.join("codey-session-models"), &known),
            "个文件",
            Some(RUNTIME_IDLE),
        ),
        TreeChild::new(
            "plans",
            "Codex 计划文件",
            codex,
            orphan_session_paths(&codex.join("plans"), &known),
            "个目录",
            Some(RUNTIME_IDLE),
        ),
        TreeChild::new(
            "shell-snapshots",
            "会话 Shell 快照",
            codex,
            orphan_session_paths(&codex.join("shell_snapshots"), &known),
            "个文件",
            Some(RUNTIME_IDLE),
        ),
    ] {
        match resolve_tree_child(&parent, child, cancel, &mut protected) {
            Ok(Some(child)) => resolved.push(child),
            Ok(None) => {}
            Err(()) => return,
        }
    }
    push_group(c, parent, resolved, protected, cancel);
}

pub(super) fn scan_database_space(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let codex = &roots.codex_home;
    let parent = ParentSpec {
        id: "database-space",
        group: CleanupGroupKind::Recommended,
        category: CleanupCategory::DatabaseSpace,
        title: "Codex 数据库空闲空间",
        source_label: format!("Codex 数据目录（{}）", codex.display()),
        basis: "数据库中已删除记录留下的空闲页，Codex 启用了增量回收但没有及时整理",
        impact: "不删除任何记录，只缩小数据库文件；整理期间 Codex 的写入可能短暂等待",
    };
    let mut resolved = Vec::new();
    for db in codex_database_files(codex) {
        if cancel.is_cancelled() {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&db) else {
            continue;
        };
        let bytes = match reclaimable_bytes(&db) {
            Ok(Some(bytes)) if bytes >= MIN_COMPACT_BYTES => bytes,
            Ok(_) => continue,
            Err(error) => {
                c.unscanned("Codex 数据库空闲空间", &db, format!("无法读取：{error}"));
                continue;
            }
        };
        let relative = db.strip_prefix(codex).unwrap_or(&db).display().to_string();
        resolved.push(ResolvedChild {
            sub_item: CleanupSubItem {
                id: format!("database-space:{relative}"),
                title: relative.clone(),
                path: db.display().to_string(),
                count: 1,
                count_unit: "个数据库",
                size_bytes: bytes,
                created_at_ms: None,
            },
            details: vec![path_detail(&db, bytes, Some("可回收的空闲页".to_string()))],
            action_title: format!("{} · {relative}", parent.title),
            action: SnapshotTargetAction::CompactDatabase {
                db,
                identity: FileFingerprint::from_metadata(&meta),
            },
        });
    }
    push_group(c, parent, resolved, Vec::new(), cancel);
}

pub(super) fn scan_codex_temp_files(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let codex = &roots.codex_home;
    let mut arg0 = list_children(&codex.join("tmp/arg0"), |name| {
        name.starts_with("codex-arg0")
    });
    arg0.extend(list_children(&codex.join("tmp/arg0-macos"), |name| {
        name.starts_with("codex-arg0")
    }));
    let mut alias = TreeChild::new(
        "arg0",
        "已退出进程的命令别名目录",
        codex,
        arg0,
        "个目录",
        Some(RUNTIME_IDLE),
    );
    alias.guard_lock_name = Some(".lock");
    alias.allow_link_leaves = true;
    let children = vec![
        alias,
        TreeChild::new(
            "temp-git",
            "临时 Git 克隆目录",
            codex,
            list_children(&codex.join(".tmp"), |name| name.starts_with("git-")),
            "个目录",
            Some(RUNTIME_IDLE),
        ),
    ];
    push_tree_group(
        c,
        ParentSpec {
            id: "codex-temp",
            group: CleanupGroupKind::Recommended,
            category: CleanupCategory::CodexTempFiles,
            title: "Codex 运行临时文件",
            source_label: format!("Codex 数据目录（{}）", codex.display()),
            basis: "Codex 进程运行时创建的命令别名与临时 Git 克隆目录，所属进程已退出或超过一天未使用",
            impact: "不影响 Codex 功能，需要时会重新创建",
        },
        children,
        cancel,
    );
}

pub(super) fn scan_rotated_logs(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let state = &roots.codey_state_dir;
    let gate = roots.codex_home.join(crate::subagent_gate::STATE_DIRECTORY);
    let rotated = list_children(state, |name| {
        name.strip_prefix("codey.log.")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
    });
    let mut trace = TreeChild::new(
        "subagent-trace",
        "子代理追踪归档",
        &roots.codex_home,
        existing([
            gate.join("subagent-traces-v1.previous.jsonl"),
            gate.join("subagent-traces-v1.previous.backup.jsonl"),
        ]),
        "个文件",
        None,
    );
    trace.lock_file = Some(gate.join("subagent-traces-v1.lock"));
    let children = vec![
        TreeChild::new(
            "diagnostic",
            "Codey 诊断日志轮转副本",
            state,
            rotated,
            "个文件",
            None,
        ),
        trace,
    ];
    push_tree_group(
        c,
        ParentSpec {
            id: "rotated-logs",
            group: CleanupGroupKind::Manual,
            category: CleanupCategory::RotatedLogs,
            title: "诊断日志历史副本",
            source_label: format!("Codey 状态目录（{}）与子代理状态目录", state.display()),
            basis: "日志写满后轮转出的旧副本，当前正在写入的日志不在其中",
            impact: "失去较早的排障记录，当前日志继续正常写入",
        },
        children,
        cancel,
    );
}

pub(super) fn scan_codex_caches(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let codex = &roots.codex_home;
    let children = vec![TreeChild::new(
        "remote-catalogs",
        "Codex 应用与插件目录缓存",
        codex,
        list_children(&codex.join("cache"), |name| !name.ends_with(".lock")),
        "项",
        None,
    )];
    push_tree_group(
        c,
        ParentSpec {
            id: "codex-caches",
            group: CleanupGroupKind::Manual,
            category: CleanupCategory::CodexCache,
            title: "Codex 远端目录缓存",
            source_label: format!("Codex 数据目录（{}）", codex.display()),
            basis: "Codex 从远端获取的应用与插件目录缓存",
            impact: "Codex 下次使用时重新下载；Codex 运行中可能正在读写缓存，建议先退出 Codex",
        },
        children,
        cancel,
    );
}
