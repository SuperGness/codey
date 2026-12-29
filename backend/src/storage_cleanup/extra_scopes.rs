//! 旧版本遗留数据、已删除会话残留、Codex 运行临时文件、数据库空闲空间、
//! 诊断日志历史副本与 Codex 可重建缓存的扫描。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::codex_threads::{
    KnownThreads, collect_referenced_attachment_ids, inspect_orphan_history,
    inspect_orphan_state_records, reclaimable_bytes,
};
use super::scanner::{ProtectedDetail, ScanCollector, path_detail, summarize_details_basis};
use super::tree::{TreeScanError, collect_tree, lock_if_released};
use super::{
    ActiveLogKind, CancelFlag, CleanupCategory, CleanupGroupKind, CleanupScanItem, CleanupSubItem,
    ForceGuard, SnapshotTargetAction, StorageCleanupRoots, TreeTarget,
};
use crate::fs_util::{
    FileFingerprint, ensure_managed_non_symlink_path, is_symlink_or_reparse_point,
};
use crate::session_sources::{codex_database_files, is_uuid, uuids_in};

/// 遗留数据最近一次写入距今不足该时长时，可能仍有其他 Codey 版本在使用，不纳入清理。
const LEGACY_IDLE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// 运行时临时文件与会话附属文件在该时长内仍可能属于进行中的任务。
const RUNTIME_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const APP_LOG_IDLE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// 当前活跃日志小于该大小时不展示为可清空项，避免刚清空后写入几行又反复提示。
pub(super) const MIN_ACTIVE_LOG_CLEAN_BYTES: u64 = 64 * 1024;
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
    let state = &roots.codey_state_dir;
    let legacy = |key, title, root: &Path, paths, unit| {
        TreeChild::new(key, title, root, paths, unit, Some(LEGACY_IDLE))
    };

    let mut codex_legacy_files = existing([
        codex.join("model-catalogs/codey.json"),
        codex.join("backups_state/computer-use-cleanup"),
        codex.join("backups_state/computer-use-repair"),
        codex.join("rollout-migrations"),
    ]);
    codex_legacy_files.extend(list_children(&codex.join("model-catalogs"), |name| {
        name.contains(".bak") || name.contains(".before-")
    }));
    codex_legacy_files.extend(list_children(codex, |name| {
        name.starts_with("config.toml.pre-codey-") || name.starts_with("config.toml.before-")
    }));
    codex_legacy_files.extend(list_children(&codex.join("sqlite"), |name| {
        name.starts_with("codex-dev.db") || name.starts_with("codex-thread-summaries-dev.db")
    }));
    let empty_threads_db = codex.join("sqlite/threads.db");
    if fs::symlink_metadata(&empty_threads_db)
        .ok()
        .is_some_and(|meta| {
            meta.is_file() && !is_symlink_or_reparse_point(&meta) && meta.len() == 0
        })
    {
        codex_legacy_files.push(empty_threads_db);
    }

    let state_codex_plus = list_children(state, |name| {
        name == "codex-plus.log"
            || name.starts_with("codex-plus.log.")
            || name == "calls.sqlite3"
            || name.starts_with("calls.sqlite3-")
            || matches!(
                name,
                "settings.json"
                    | "latest-status.json"
                    | "host-launch.env"
                    | "electron-fuses.json"
                    | "router-token"
                    | "runtime-misc-model"
            )
    });

    let mut children = vec![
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
        legacy(
            "state-legacy-updates",
            "早期状态目录内的旧更新包",
            state,
            existing([state.join("updates")]),
            "个目录",
        ),
        legacy(
            "state-legacy-backups",
            "早期状态目录内的旧会话备份",
            state,
            existing([state.join("backups")]),
            "个目录",
        ),
        legacy(
            "state-legacy-codex-plus",
            "早期 CodexPlus 运行日志与状态",
            state,
            state_codex_plus,
            "项",
        ),
        legacy(
            "config-legacy-workflow",
            "已下线工作流模块残留",
            config,
            existing([
                config.join("workflow.sqlite"),
                config.join("workflow.sqlite-wal"),
                config.join("workflow.sqlite-shm"),
                config.join("workflow.sqlite-journal"),
                config.join("workflow-artifacts"),
            ]),
            "项",
        ),
        legacy(
            "config-legacy-backups",
            "早期消息删除与供应商备份",
            config,
            existing([
                config.join("message-delete-backups"),
                config.join("global-provider-backups"),
                config.join("session-repair-marker-v1.json"),
            ]),
            "项",
        ),
        legacy(
            "codex-legacy-files",
            "旧版模型目录与修复备份",
            codex,
            codex_legacy_files,
            "项",
        ),
    ];

    if let Some(legacy_dir) = &roots.legacy_codey_dir {
        children.push(legacy(
            "legacy-codey-home",
            "早期 Codey 独立数据目录",
            legacy_dir,
            existing([
                legacy_dir.join("desktop.sqlite"),
                legacy_dir.join("desktop.sqlite-wal"),
                legacy_dir.join("desktop.sqlite-shm"),
                legacy_dir.join("desktop.sqlite-journal"),
                legacy_dir.join("desktop-device-id"),
            ]),
            "项",
        ));
    }

    push_tree_group(
        c,
        ParentSpec {
            id: "legacy-residues",
            group: CleanupGroupKind::Recommended,
            category: CleanupCategory::LegacyResidue,
            title: "旧版本遗留数据",
            source_label: "Codey 配置/状态目录、早期数据目录与 Codex 数据目录".to_string(),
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

fn orphan_session_dirs(dir: &Path, known: &KnownThreads) -> Vec<PathBuf> {
    list_children(dir, |name| is_uuid(name) && !known.contains(name))
}

fn is_empty_real_dir(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_dir() || is_symlink_or_reparse_point(&meta) {
        return false;
    }
    fs::read_dir(path)
        .ok()
        .is_some_and(|mut entries| entries.next().is_none())
}

fn attachment_references(codex: &Path) -> Result<HashSet<String>, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct PastedIndex {
        attachment_paths: Vec<String>,
    }
    let path = codex.join("attachments/pasted-text-attachments.json");
    let mut ids = collect_referenced_attachment_ids(codex)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && !is_symlink_or_reparse_point(&meta) => {
            let bytes = crate::fs_util::read_bounded(&path, 8 * 1024 * 1024)
                .map_err(|error| format!("读取 {} 失败，{error}", path.display()))?;
            let index: PastedIndex = serde_json::from_slice(&bytes).map_err(|error| {
                format!(
                    "{} 中的 attachmentPaths 必须是路径数组，{error}",
                    path.display()
                )
            })?;
            for text in index.attachment_paths {
                ids.extend(uuids_in(&text));
            }
        }
        Ok(_) => return Err(format!("粘贴附件索引不是普通文件，{}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("读取 {} 属性失败，{error}", path.display())),
    }
    Ok(ids)
}

// 预览后索引、会话或附件登记可能变化，单独复核文件指纹无法发现这些变化。
pub(super) fn referenced_session_files<'a>(
    home: &Path,
    targets: &'a [TreeTarget],
) -> Result<HashSet<&'a Path>, String> {
    let known = KnownThreads::load(home)?;
    if known.is_empty() {
        return Err("已无法确认任何存活会话，请重新扫描".into());
    }
    let dir = home.join("attachments");
    let attachments = if targets.iter().any(|target| target.path.starts_with(&dir)) {
        attachment_references(home)?
    } else {
        HashSet::new()
    };
    Ok(targets
        .iter()
        .map(|t| t.path.as_path())
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            uuids_in(&name)
                .iter()
                .any(|id| known.contains(id) || attachments.contains(id))
        })
        .collect())
}

fn orphan_attachment_dirs(codex: &Path, known: &KnownThreads) -> Result<Vec<PathBuf>, String> {
    let attachments_dir = codex.join("attachments");
    match fs::symlink_metadata(&attachments_dir) {
        Ok(meta) if meta.is_dir() && !is_symlink_or_reparse_point(&meta) => {}
        Ok(_) => {
            return Err(format!(
                "附件路径不是普通目录，{}",
                attachments_dir.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("无法读取附件目录：{error}")),
    }
    let referenced = attachment_references(codex)?;
    let mut orphans = Vec::new();
    for child in list_children(&attachments_dir, is_uuid) {
        let Ok(meta) = fs::symlink_metadata(&child) else {
            continue;
        };
        if !meta.is_dir() || is_symlink_or_reparse_point(&meta) {
            continue;
        }
        let lower = child
            .file_name()
            .map(|name| name.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if !referenced.contains(&lower) && !known.contains(&lower) {
            orphans.push(child);
        }
    }
    Ok(orphans)
}

fn empty_worktree_dirs(codex: &Path) -> Vec<PathBuf> {
    list_children(&codex.join("worktrees"), |name| {
        name != ".metadata_never_index"
    })
    .into_iter()
    .filter(|path| is_empty_real_dir(path))
    .collect()
}

pub(super) fn scan_deleted_session_data(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let codex = &roots.codex_home;
    let dbs = match codex_database_files(codex) {
        Ok(dbs) => dbs,
        Err(reason) => return c.unscanned("已删除会话的残留数据", codex, reason),
    };
    let known = match KnownThreads::from_databases(codex, &dbs) {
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
        basis: "会话正文已缺失且不在会话索引、桌面端会话列表及存活父子关系中，无法再被打开；按会话 ID 命名的附属缓存也一并核对",
        impact: "不影响现有会话；已删除会话遗留的历史记录、僵尸会话表行、模型记录、生成产物、浏览缓存和空壳工作树一并移除",
    };

    let mut resolved = Vec::new();
    for db in dbs {
        if cancel.is_cancelled() {
            return;
        }
        let name = db
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Ok(meta) = fs::symlink_metadata(&db) else {
            continue;
        };
        let relative = db.strip_prefix(codex).unwrap_or(&db).display().to_string();
        if name.starts_with("thread_history_") {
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
                    id: format!("deleted-sessions:history:{relative}"),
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
        } else {
            let state_orphans = match inspect_orphan_state_records(&db, &known) {
                Ok(orphans) => orphans,
                Err(error) => {
                    c.unscanned("Codex 会话状态库", &db, format!("无法读取：{error}"));
                    continue;
                }
            };
            if state_orphans.thread_ids.is_empty() {
                continue;
            }
            let count = state_orphans.thread_ids.len();
            resolved.push(ResolvedChild {
                sub_item: CleanupSubItem {
                    id: format!("deleted-sessions:state:{relative}"),
                    title: format!("僵尸会话与孤立子代理记录（{relative}）"),
                    path: db.display().to_string(),
                    count,
                    count_unit: "个会话",
                    size_bytes: state_orphans.estimated_bytes,
                    created_at_ms: None,
                },
                details: vec![path_detail(
                    &db,
                    state_orphans.estimated_bytes,
                    Some(format!("{count} 个已失效会话或孤立子代理记录")),
                )],
                action_title: format!("{} · {relative}", parent.title),
                action: SnapshotTargetAction::OrphanStateThreads {
                    db,
                    identity: FileFingerprint::from_metadata(&meta),
                    thread_ids: state_orphans.thread_ids,
                },
            });
        }
    }

    let mut tree_children = vec![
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
        TreeChild::new(
            "empty-worktrees",
            "空壳工作树目录",
            codex,
            empty_worktree_dirs(codex),
            "个目录",
            Some(RUNTIME_IDLE),
        ),
        TreeChild::new(
            "generated-images",
            "已删除会话的生成图片",
            codex,
            orphan_session_paths(&codex.join("generated_images"), &known),
            "个目录或文件",
            Some(RUNTIME_IDLE),
        ),
        TreeChild::new(
            "visualizations",
            "已删除会话的可视化产物",
            codex,
            orphan_session_paths(&codex.join("visualizations"), &known),
            "个目录或文件",
            Some(RUNTIME_IDLE),
        ),
        TreeChild::new(
            "browser-sessions",
            "已删除会话的浏览器缓存",
            codex,
            orphan_session_paths(&codex.join("browser/sessions"), &known),
            "个目录或文件",
            Some(RUNTIME_IDLE),
        ),
    ];

    match orphan_attachment_dirs(codex, &known) {
        Ok(paths) if !paths.is_empty() => {
            tree_children.push(TreeChild::new(
                "attachments",
                "孤立对话附件与空目录",
                codex,
                paths,
                "个目录",
                Some(RUNTIME_IDLE),
            ));
        }
        Ok(_) => {}
        Err(reason) => c.unscanned("Codex 对话附件目录", &codex.join("attachments"), reason),
    }

    let mut protected = Vec::new();
    for child in tree_children {
        match resolve_tree_child(&parent, child, cancel, &mut protected) {
            Ok(Some(child)) => resolved.push(child),
            Ok(None) => {}
            Err(()) => return,
        }
    }
    push_group(c, parent, resolved, protected, cancel);

    let session_worktrees: Vec<PathBuf> = orphan_session_dirs(&codex.join("worktrees"), &known)
        .into_iter()
        .filter(|path| !is_empty_real_dir(path))
        .collect();
    if !session_worktrees.is_empty() {
        push_tree_group(
            c,
            ParentSpec {
                id: "deleted-session-worktrees",
                group: CleanupGroupKind::Manual,
                category: CleanupCategory::DeletedSessionData,
                title: "已删除会话的非空工作树",
                source_label: format!("Codex 数据目录（{}）", codex.display()),
                basis: "按会话 ID 命名且不在现有会话索引或数据库中的非空工作树目录",
                impact: "不影响现有会话，但工作树中可能保留尚未合并的本地改动；清理前请确认无需保留",
            },
            vec![TreeChild::new(
                "session-worktrees",
                "已删除会话的非空工作树",
                codex,
                session_worktrees,
                "个目录",
                Some(RUNTIME_IDLE),
            )],
            cancel,
        );
    }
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
        title: "数据库空闲空间与 WAL 日志",
        source_label: format!("Codex 数据目录（{}）与 Codey 配置目录", codex.display()),
        basis: "数据库中已删除记录留下的空闲页或尚未截断的膨胀 WAL 日志",
        impact: "不删除任何业务记录，只缩小数据库或 WAL 文件；整理期间读写可能短暂等待",
    };
    let mut candidates = Vec::new();
    match codex_database_files(codex) {
        Ok(dbs) => candidates.extend(dbs.into_iter().map(|db| (codex.as_path(), db))),
        Err(reason) => c.unscanned("Codex 数据库空闲空间", codex, reason),
    }
    let outbox_db = roots.codey_config_dir.join("notification-outbox.sqlite3");
    if fs::symlink_metadata(&outbox_db)
        .ok()
        .is_some_and(|meta| meta.is_file() && !is_symlink_or_reparse_point(&meta))
    {
        candidates.push((roots.codey_config_dir.as_path(), outbox_db));
    }
    if let Some(bundle_cache) = &roots.codex_bundle_cache_dir {
        let url_cache_db = bundle_cache.join("Cache.db");
        if fs::symlink_metadata(&url_cache_db)
            .ok()
            .is_some_and(|meta| meta.is_file() && !is_symlink_or_reparse_point(&meta))
        {
            candidates.push((bundle_cache.as_path(), url_cache_db));
        }
    }

    let mut resolved = Vec::new();
    for (db_root, db) in candidates {
        if cancel.is_cancelled() {
            return;
        }
        let Ok(meta) = fs::symlink_metadata(&db) else {
            continue;
        };
        let bytes = match reclaimable_bytes(&db) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(error) => {
                c.unscanned("数据库空闲空间", &db, format!("无法读取：{error}"));
                continue;
            }
        };
        let relative = db
            .strip_prefix(db_root)
            .unwrap_or(&db)
            .display()
            .to_string();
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
            details: vec![path_detail(
                &db,
                bytes,
                Some("可回收的空闲页或膨胀 WAL".to_string()),
            )],
            action_title: format!("{} · {relative}", parent.title),
            action: SnapshotTargetAction::CompactDatabase {
                root: db_root.to_path_buf(),
                db,
                identity: FileFingerprint::from_metadata(&meta),
            },
        });
    }
    push_group(c, parent, resolved, Vec::new(), cancel);
}

fn is_session_hash(name: &str) -> bool {
    name.len() == 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn is_retired_gate_root_lock(name: &str) -> bool {
    matches!(
        name,
        "hook-state.lock" | "orchestrator-admission.lock" | "orchestrator-ledger-v1.lock"
    ) || name
        .strip_prefix("orchestrator-ledger-v1.lock.")
        .is_some_and(is_session_hash)
}

fn entry_has_contended_lock(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if is_symlink_or_reparse_point(&meta) {
        return false;
    }
    if meta.is_file() {
        return path.extension().and_then(|ext| ext.to_str()) == Some("lock")
            && lock_if_released(path).is_err();
    }
    if !meta.is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return true;
    };
    for entry in entries.flatten() {
        let child = entry.path();
        if child.extension().and_then(|ext| ext.to_str()) == Some("lock")
            && fs::symlink_metadata(&child)
                .ok()
                .is_some_and(|m| m.is_file() && !is_symlink_or_reparse_point(&m))
            && lock_if_released(&child).is_err()
        {
            return true;
        }
    }
    false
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

    let gate = codex.join(crate::subagent_gate::STATE_DIRECTORY);
    let gate_stale: Vec<PathBuf> = list_children(&gate, |name| {
        is_session_hash(name) || is_retired_gate_root_lock(name)
    })
    .into_iter()
    .filter(|path| !entry_has_contended_lock(path))
    .collect();

    let plugin_trash = list_children(&roots.codey_state_dir.join("codey-plugins"), |name| {
        name.starts_with(".trash-")
    });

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
        TreeChild::new(
            "subagent-gate-sessions",
            "已结束会话的子代理门禁状态",
            codex,
            gate_stale,
            "项",
            Some(RUNTIME_IDLE),
        ),
        TreeChild::new(
            "plugin-trash",
            "插件安装与卸载残留暂存",
            &roots.codey_state_dir,
            plugin_trash,
            "项",
            Some(RUNTIME_IDLE),
        ),
    ];
    push_tree_group(
        c,
        ParentSpec {
            id: "codex-temp",
            group: CleanupGroupKind::Recommended,
            category: CleanupCategory::CodexTempFiles,
            title: "Codex 与 Codey 运行临时文件",
            source_label: format!("Codex 数据目录（{}）与 Codey 状态目录", codex.display()),
            basis: "运行期创建的命令别名、临时 Git 克隆、闲置子代理门禁目录与插件暂存，所属进程已退出或超过一天未使用",
            impact: "不影响正常功能，需要时会重新创建",
        },
        children,
        cancel,
    );
}

fn scan_active_logs(c: &mut ScanCollector, roots: &StorageCleanupRoots, cancel: &CancelFlag) {
    let gate = roots.codex_home.join(crate::subagent_gate::STATE_DIRECTORY);
    let candidates = [
        (
            "diagnostic",
            "Codey 当前诊断日志",
            roots.codey_state_dir.as_path(),
            roots.codey_state_dir.join("codey.log"),
            ActiveLogKind::Diagnostic,
        ),
        (
            "error",
            "Codey 当前错误日志",
            roots.codey_state_dir.as_path(),
            roots.codey_state_dir.join("codey-errors.log"),
            ActiveLogKind::Error,
        ),
        (
            "subagent-trace",
            "当前子代理追踪日志",
            roots.codex_home.as_path(),
            gate.join("subagent-traces-v1.jsonl"),
            ActiveLogKind::SubagentTrace,
        ),
    ];
    let parent = ParentSpec {
        id: "active-logs",
        group: CleanupGroupKind::Manual,
        category: CleanupCategory::RotatedLogs,
        title: "当前运行与追踪日志",
        source_label: format!(
            "Codey 状态目录（{}）与子代理状态目录",
            roots.codey_state_dir.display()
        ),
        basis: "当前持续写入且体积超过 64 KiB 的诊断、错误与子代理追踪日志；清空时与写入器或模块锁协调截断",
        impact: "清空已有排障与追踪记录，文件本身保留且程序可继续正常写入",
    };

    let mut resolved = Vec::new();
    let mut protected = Vec::new();
    for (key, title, root, path, kind) in candidates {
        if cancel.is_cancelled() {
            return;
        }
        match ensure_managed_non_symlink_path(root, &path) {
            Ok(meta) if meta.is_file() && meta.len() >= MIN_ACTIVE_LOG_CLEAN_BYTES => {
                let size_bytes = meta.len();
                let child_id = format!("{}:{key}", parent.id);
                resolved.push(ResolvedChild {
                    sub_item: CleanupSubItem {
                        id: child_id,
                        title: title.to_string(),
                        path: path.display().to_string(),
                        count: 1,
                        count_unit: "个文件",
                        size_bytes,
                        created_at_ms: None,
                    },
                    details: vec![path_detail(&path, size_bytes, Some(title.to_string()))],
                    action_title: format!("{} · {title}", parent.title),
                    action: SnapshotTargetAction::TruncateActiveLog {
                        kind,
                        root: root.to_path_buf(),
                        path,
                    },
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                protected.push(ProtectedDetail::locked(path_detail(
                    &path,
                    0,
                    Some(format!("路径核验未通过：{error}")),
                )));
            }
        }
    }
    push_group(c, parent, resolved, protected, cancel);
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

    if !cancel.is_cancelled() {
        scan_active_logs(c, roots, cancel);
    }
}

pub(super) fn scan_codex_config_backups(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let codex = &roots.codex_home;
    let mut codex_baks = existing([codex.join(".codex-global-state.json.bak")]);
    codex_baks.extend(list_children(codex, |name| {
        name == "config.toml.bak"
            || name.strip_prefix("config.toml.bak.").is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
            })
    }));
    codex_baks.extend(list_children(&codex.join("backups"), |_| true));

    let unreadable_configs = list_children(&roots.codey_config_dir, |name| {
        name.contains(".unreadable-")
    });

    push_tree_group(
        c,
        ParentSpec {
            id: "codex-config-backups",
            group: CleanupGroupKind::Manual,
            category: CleanupCategory::StartupBackups,
            title: "Codex 状态与配置旧备份",
            source_label: format!("Codex 数据目录（{}）与 Codey 配置目录", codex.display()),
            basis: "Codex 自身生成的配置/全局状态 .bak 副本、backups 目录以及无法解析的配置保护副本",
            impact: "保留当前生效的 config.toml 与全局状态，仅移除旧副本",
        },
        vec![
            TreeChild::new(
                "codex-state-bak",
                "Codex 配置与全局状态旧备份",
                codex,
                codex_baks,
                "项",
                None,
            ),
            TreeChild::new(
                "unreadable-codey-config",
                "Codey 损坏配置保护副本",
                &roots.codey_config_dir,
                unreadable_configs,
                "个文件",
                None,
            ),
        ],
        cancel,
    );
}

pub(super) fn scan_uninstalled_plugin_data(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let plugins_root = roots.codey_state_dir.join("codey-plugins");
    let state_path = plugins_root.join("state.json");
    let Ok(meta) = fs::symlink_metadata(&state_path) else {
        return;
    };
    if !meta.is_file() || is_symlink_or_reparse_point(&meta) {
        return;
    }
    let Ok(bytes) = crate::fs_util::read_bounded(&state_path, 4 * 1024 * 1024) else {
        return;
    };
    let Ok(state_json) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return;
    };
    let Some(installed_map) = state_json
        .get("plugins")
        .and_then(serde_json::Value::as_object)
    else {
        return;
    };
    let retained_dirs: Vec<PathBuf> = list_children(&plugins_root.join("installed"), |name| {
        !name.starts_with('.') && !installed_map.contains_key(name)
    });
    if retained_dirs.is_empty() {
        return;
    }
    push_tree_group(
        c,
        ParentSpec {
            id: "uninstalled-plugin-data",
            group: CleanupGroupKind::Manual,
            category: CleanupCategory::PluginLogs,
            title: "已卸载插件保留的数据",
            source_label: format!("Codey 插件目录（{}）", plugins_root.display()),
            basis: "已从 Codey 卸载但当初选择保留数据目录的插件残留",
            impact: "删除后若再次安装该插件，需要重新配置并重新生成本地数据",
        },
        vec![TreeChild::new(
            "retained",
            "未登记在已安装列表中的插件目录",
            &roots.codey_state_dir,
            retained_dirs,
            "个目录",
            None,
        )],
        cancel,
    );
}

pub(super) fn scan_codex_caches(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let codex = &roots.codex_home;
    let mut remote_catalogs = list_children(&codex.join("cache"), |name| !name.ends_with(".lock"));
    remote_catalogs.extend(existing([codex.join("models_cache.json")]));

    let mut plugin_sync = TreeChild::new(
        "plugin-sync",
        "插件市场同步暂存目录",
        codex,
        existing([
            codex.join(".tmp/bundled-marketplaces"),
            codex.join(".tmp/plugins-remote"),
            codex.join(".tmp/marketplaces"),
        ]),
        "个目录",
        None,
    );
    plugin_sync.lock_file = Some(codex.join(".tmp/plugins.sync.lock"));

    let children = vec![
        TreeChild::new(
            "remote-catalogs",
            "Codex 应用与模型目录缓存",
            codex,
            remote_catalogs,
            "项",
            None,
        ),
        plugin_sync,
        TreeChild::new(
            "browser-sessions",
            "内置浏览器历史会话缓存",
            codex,
            list_children(&codex.join("browser/sessions"), |name| {
                uuids_in(name).is_empty()
            }),
            "项",
            Some(APP_LOG_IDLE),
        ),
        TreeChild::new(
            "ambient-suggestions",
            "环境建议缓存",
            codex,
            list_children(&codex.join("ambient-suggestions"), |_| true),
            "项",
            Some(APP_LOG_IDLE),
        ),
        TreeChild::new(
            "generated-images",
            "生成图片缓存",
            codex,
            list_children(&codex.join("generated_images"), |name| {
                uuids_in(name).is_empty()
            }),
            "项",
            Some(APP_LOG_IDLE),
        ),
        TreeChild::new(
            "visualizations",
            "可视化产物缓存",
            codex,
            list_children(&codex.join("visualizations"), |name| {
                uuids_in(name).is_empty()
            }),
            "项",
            Some(APP_LOG_IDLE),
        ),
    ];
    push_tree_group(
        c,
        ParentSpec {
            id: "codex-caches",
            group: CleanupGroupKind::Manual,
            category: CleanupCategory::CodexCache,
            title: "Codex 远端目录与功能缓存",
            source_label: format!("Codex 数据目录（{}）", codex.display()),
            basis: "Codex 从远端拉取的应用/模型目录缓存、插件市场同步暂存、7 天前的浏览器与建议缓存，以及 7 天前的生成图片和可视化产物",
            impact: "按需清理；正被读写或占用的缓存会自动保留，远端缓存会重新下载，生成图片和可视化产物需要重新生成",
        },
        children,
        cancel,
    );
}

#[cfg(windows)]
fn active_runtime_copy_keys() -> Result<HashSet<String>, String> {
    let processes = codey_runtime_core::windows_enumerate_processes()
        .map_err(|error| format!("无法检查 Codex 运行副本占用情况：{error}"))?;
    Ok(processes
        .into_iter()
        .filter_map(|process| process.executable_path)
        .filter_map(|path| path.parent().map(|parent| parent.to_path_buf()))
        .map(|path| crate::fs_util::windows_path_comparison_key(&path))
        .collect())
}

#[cfg(not(windows))]
fn active_runtime_copy_keys() -> Result<HashSet<String>, String> {
    Ok(HashSet::new())
}

fn is_runtime_copy(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let mut parts = name.splitn(2, '-');
    let hash = parts.next().unwrap_or_default();
    if hash.len() != 16 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return false;
    }
    if let Some(suffix) = parts.next()
        && (suffix.len() != 8 || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_dir() || is_symlink_or_reparse_point(&meta) {
        return false;
    }
    let Ok(manifest) = crate::fs_util::read_bounded(&path.join(".codey-staged.json"), 64 * 1024)
    else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&manifest) else {
        return false;
    };
    let Some(files) = value.get("files").and_then(serde_json::Value::as_array) else {
        return false;
    };
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(1) || files.len() != 4 {
        return false;
    }
    [
        "codex.exe",
        "codex-code-mode-host.exe",
        "codex-windows-sandbox-setup.exe",
        "codex-command-runner.exe",
    ]
    .iter()
    .all(|name| {
        files
            .iter()
            .find(|file| file.get("name").and_then(serde_json::Value::as_str) == Some(*name))
            .and_then(|file| file.get("len").and_then(serde_json::Value::as_u64))
            .is_some_and(|len| {
                fs::symlink_metadata(path.join(name)).is_ok_and(|meta| {
                    meta.is_file() && meta.len() == len && !is_symlink_or_reparse_point(&meta)
                })
            })
    })
}

pub(super) fn scan_codex_runtime(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let Some(runtime_root) = roots.codey_runtime_dir.as_ref() else {
        return;
    };
    let active_copies = match active_runtime_copy_keys() {
        Ok(active_copies) => active_copies,
        Err(reason) => {
            c.unscanned("Codex 运行副本", runtime_root, reason);
            return;
        }
    };
    let mut copies = list_children(runtime_root, |_| true)
        .into_iter()
        .filter(|path| is_runtime_copy(path))
        .collect::<Vec<_>>();
    copies.sort_by(|a, b| {
        let a_modified = fs::symlink_metadata(a.join(".codey-staged.json"))
            .or_else(|_| fs::symlink_metadata(a))
            .and_then(|meta| meta.modified())
            .ok();
        let b_modified = fs::symlink_metadata(b.join(".codey-staged.json"))
            .or_else(|_| fs::symlink_metadata(b))
            .and_then(|meta| meta.modified())
            .ok();
        b_modified.cmp(&a_modified).then_with(|| a.cmp(b))
    });
    if copies.len() <= 1 {
        return;
    }
    copies.remove(0);
    copies.retain(|path| !active_copies.contains(&crate::fs_util::windows_path_comparison_key(path)));
    let parent = ParentSpec {
        id: "codex-runtime",
        group: CleanupGroupKind::Recommended,
        category: CleanupCategory::CodexRuntime,
        title: "旧版 Codex 运行副本",
        source_label: format!("Codex 运行副本目录（{}）", runtime_root.display()),
        basis: "保留最近一次副本，其他完整副本已超过 24 小时未更新",
        impact: "删除后切换到旧版时需要重新准备运行文件；正在使用的文件会自动保留",
    };
    push_tree_group(
        c,
        parent,
        vec![TreeChild::new(
            "stale-copies",
            "历史运行副本",
            runtime_root,
            copies,
            "个目录",
            Some(RUNTIME_IDLE),
        )],
        cancel,
    );
}
