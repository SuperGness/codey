use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::codex_app::scan_codex_app_cache;
use super::codex_threads::KnownThreads;
use super::extra_scopes::{
    scan_codex_caches, scan_codex_config_backups, scan_codex_temp_files, scan_database_space,
    scan_deleted_session_data, scan_legacy_residues, scan_rotated_logs,
    scan_uninstalled_plugin_data,
};
use super::overview::{attribute_cleanable_bytes, scan_storage_overview};
use super::tree::{TreeScanError, collect_tree};
use super::updates_cleaner::scan_updates_directory;
use super::{
    CancelFlag, CleanupCategory, CleanupGroupKind, CleanupPathDetail, CleanupScanItem,
    CleanupSubItem, ForceGuard, ForceTarget, MAX_INLINE_PATHS_PER_ITEM, OrphanSessionMeta,
    PinnedManagedRoot, ScanProgress, ScanSnapshot, SnapshotActionEntry, SnapshotTargetAction,
    StorageCleanupRoots, StorageOverviewRoot, StorageScanReport, UnscannedScope,
    VerifiedFileTarget,
};
use crate::codex_config::{StartupBackupDirState, inspect_startup_backups_at};
use crate::codey_plugins::{inspect_logs_for_cleanup, logs::PluginLogScanState};
use crate::fs_util::{FileFingerprint, is_symlink_or_reparse_point, timestamp_millis};
use crate::renderer_asset_patch::{
    PATCH_CACHE_SUBDIR, PATCH_CACHE_TEMP_GRACE, active_patch_cache_snapshot,
    is_recognized_cache_file, is_recognized_cache_temp_file,
};
use crate::route_request_log::inspect_route_request_log_files;
use crate::session_index_cleanup::inspect_sessions_readonly;
use crate::session_transfer::{SessionTransferFileStatus, inspect_transfer_files_readonly};

const STAGE_UPDATES: &str = "更新安装包";
const STAGE_PATCH_CACHE: &str = "页面补丁缓存";
const STAGE_TRANSFERS: &str = "会话传输暂存";
const STAGE_STARTUP_BACKUPS: &str = "启动配置备份";
const STAGE_PLUGIN_LOGS: &str = "插件日志";
const STAGE_REQUEST_LOGS: &str = "请求日志";
const STAGE_LEGACY: &str = "旧版本遗留数据";
const STAGE_ROTATED_LOGS: &str = "诊断日志历史副本";
const STAGE_CODEX_CACHE: &str = "Codex 缓存";
const STAGE_CODEX_TEMP: &str = "Codex 临时文件";
const STAGE_CODEX_APP: &str = "Codex 应用缓存";
const STAGE_DELETED_SESSIONS: &str = "已删除会话残留";
const STAGE_DATABASE_SPACE: &str = "数据库空闲空间";
const STAGE_SESSIONS: &str = "会话与索引核对";
const STAGE_OVERVIEW: &str = "空间占用统计";
const STAGE_COUNT: usize = 15;

type ScopeScanner = fn(&mut ScanCollector, &StorageCleanupRoots, &CancelFlag);

pub(super) fn build_capped_path_details(
    mut all: Vec<CleanupPathDetail>,
) -> (Vec<CleanupPathDetail>, usize) {
    all.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });
    if all.len() <= MAX_INLINE_PATHS_PER_ITEM {
        (all, 0)
    } else {
        let truncated = all.len() - MAX_INLINE_PATHS_PER_ITEM;
        all.truncate(MAX_INLINE_PATHS_PER_ITEM);
        (all, truncated)
    }
}

pub(super) fn path_detail(path: &Path, size_bytes: u64, note: Option<String>) -> CleanupPathDetail {
    CleanupPathDetail {
        path: path.display().to_string(),
        size_bytes,
        note,
        locked: false,
    }
}

fn sort_group_items(items: &mut [CleanupScanItem]) {
    items.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.category.sort_rank().cmp(&b.category.sort_rank()))
            .then_with(|| a.title.cmp(&b.title))
    });
}

/// 多条受保护明细合并成一条摘要依据：单条直接用原因，多条附上总数。
pub(super) fn summarize_basis(details: &[CleanupPathDetail], fallback: &str, unit: &str) -> String {
    let first = details
        .first()
        .and_then(|detail| detail.note.clone())
        .unwrap_or_else(|| fallback.to_string());
    if details.len() <= 1 {
        first
    } else {
        format!("{first}（共 {} {unit}，展开查看逐项原因）", details.len())
    }
}

/// 受保护条目中的一条路径；`force` 给出用户确认后强制删除时的受管根目录与复核条件。
pub(super) struct ProtectedDetail {
    pub detail: CleanupPathDetail,
    pub force: Option<(PathBuf, ForceGuard)>,
}

impl ProtectedDetail {
    pub(super) fn locked(detail: CleanupPathDetail) -> Self {
        Self {
            detail,
            force: None,
        }
    }

    pub(super) fn forceable(detail: CleanupPathDetail, root: &Path, guard: ForceGuard) -> Self {
        Self {
            detail,
            force: Some((root.to_path_buf(), guard)),
        }
    }

    pub(super) fn new(detail: CleanupPathDetail, force: Option<(&Path, ForceGuard)>) -> Self {
        match force {
            Some((root, guard)) => Self::forceable(detail, root, guard),
            None => Self::locked(detail),
        }
    }
}

pub(super) fn summarize_details_basis(
    entries: &[ProtectedDetail],
    fallback: &str,
    unit: &str,
) -> String {
    let details: Vec<_> = entries.iter().map(|entry| entry.detail.clone()).collect();
    summarize_basis(&details, fallback, unit)
}

/// 单个扫描阶段的输出；并行阶段各自持有一份，最后合并。
#[derive(Default)]
pub(super) struct ScanCollector {
    pub recommended: Vec<CleanupScanItem>,
    pub manual: Vec<CleanupScanItem>,
    pub protected: Vec<CleanupScanItem>,
    pub unscanned: Vec<UnscannedScope>,
    pub actions: HashMap<String, SnapshotActionEntry>,
    pub action_order: Vec<String>,
}

impl ScanCollector {
    pub(super) fn push(&mut self, item: CleanupScanItem) {
        match item.group {
            CleanupGroupKind::Recommended => self.recommended.push(item),
            CleanupGroupKind::Manual => self.manual.push(item),
            CleanupGroupKind::Protected => self.protected.push(item),
        }
    }

    pub(super) fn push_action(
        &mut self,
        id: &str,
        title: impl Into<String>,
        category: CleanupCategory,
        action: SnapshotTargetAction,
    ) {
        self.action_order.push(id.to_string());
        self.actions.insert(
            id.to_string(),
            SnapshotActionEntry {
                id: id.to_string(),
                title: title.into(),
                category,
                action,
            },
        );
    }

    /// 推入受保护条目：可强制删除的路径收集目录树并登记强制删除动作，其余路径标记为锁定。
    pub(super) fn push_protected(
        &mut self,
        base: CleanupScanItem,
        entries: Vec<ProtectedDetail>,
        unit: &'static str,
        cancel: &CancelFlag,
        customize: impl FnOnce(&mut CleanupScanItem),
    ) {
        let mut targets = Vec::new();
        let mut details = Vec::new();
        for entry in entries {
            let mut detail = entry.detail;
            match entry.force {
                Some((root, guard)) => {
                    match collect_tree(&root, Path::new(&detail.path), cancel, false) {
                        Ok(scan) => {
                            // 以实际收集到的文件大小为准，保证可删除部分不超过条目总大小。
                            detail.size_bytes = scan.target.size_bytes;
                            targets.push(ForceTarget {
                                root,
                                target: scan.target,
                                guard,
                            });
                        }
                        Err(TreeScanError::Missing) => continue,
                        Err(TreeScanError::Cancelled) => return,
                        Err(TreeScanError::Rejected(reason)) => {
                            detail.locked = true;
                            detail.note = Some(match detail.note.take() {
                                Some(note) => format!("{note}；{reason}"),
                                None => reason,
                            });
                        }
                    }
                }
                None => detail.locked = true,
            }
            details.push(detail);
        }
        if details.is_empty() {
            return;
        }
        let mut item = base.with_details(details, unit);
        customize(&mut item);
        if !targets.is_empty() {
            item.overridable = true;
            item.overridable_bytes = targets.iter().fold(0u64, |sum, target| {
                sum.saturating_add(target.target.size_bytes)
            });
            let id = item.id.clone();
            let title = item.title.clone();
            self.push_action(
                &id,
                title,
                item.category,
                SnapshotTargetAction::ForceTrees { targets },
            );
        }
        self.push(item);
    }

    pub(super) fn unscanned(&mut self, scope: &str, path: &Path, reason: impl Into<String>) {
        self.unscanned.push(UnscannedScope {
            scope: scope.to_string(),
            path: path.display().to_string(),
            reason: reason.into(),
        });
    }

    pub(super) fn io_error(&mut self, scope: &str, path: &Path, error: &std::io::Error) {
        let reason = if error.kind() == std::io::ErrorKind::PermissionDenied {
            "目录无访问权限，已跳过该范围".to_string()
        } else {
            format!("无法读取目录：{error}")
        };
        self.unscanned(scope, path, reason);
    }

    fn merge(&mut self, other: ScanCollector) {
        self.recommended.extend(other.recommended);
        self.manual.extend(other.manual);
        self.protected.extend(other.protected);
        self.unscanned.extend(other.unscanned);
        self.action_order.extend(other.action_order);
        self.actions.extend(other.actions);
    }
}

fn run_stage(
    progress: &ScanProgress,
    name: &'static str,
    collector: &mut ScanCollector,
    stage: impl FnOnce(&mut ScanCollector),
) {
    progress.begin(name);
    stage(collector);
    progress.finish(name);
}

#[cfg(all(test, feature = "unit-tests"))]
pub(crate) fn scan_storage_cleanup(
    scan_id: String,
    roots: StorageCleanupRoots,
    cancel: &CancelFlag,
) -> Option<(StorageScanReport, ScanSnapshot)> {
    scan_storage_cleanup_with_progress(scan_id, roots, cancel, &ScanProgress::default())
}

pub(crate) fn scan_storage_cleanup_with_progress(
    scan_id: String,
    roots: StorageCleanupRoots,
    cancel: &CancelFlag,
    progress: &ScanProgress,
) -> Option<(StorageScanReport, ScanSnapshot)> {
    if cancel.is_cancelled() {
        return None;
    }
    progress.set_total(STAGE_COUNT);
    let pinned_roots: HashMap<PathBuf, PinnedManagedRoot> = roots
        .managed_roots()
        .into_iter()
        .filter_map(|root| PinnedManagedRoot::capture(root).map(|pinned| (root.clone(), pinned)))
        .collect();

    // 会话核对与空间统计需要遍历较大的目录，与其余阶段并行执行。
    let (mut collector, sessions, overview) = std::thread::scope(|scope| {
        // 会话核对与已删除会话残留都要读取全部会话来源和线程历史库，放在同一后台线程依次执行。
        let sessions = scope.spawn(|| {
            let mut collector = ScanCollector::default();
            run_stage(progress, STAGE_SESSIONS, &mut collector, |c| {
                scan_sessions_audit(c, &roots, cancel)
            });
            run_stage(progress, STAGE_DELETED_SESSIONS, &mut collector, |c| {
                scan_deleted_session_data(c, &roots, cancel)
            });
            run_stage(progress, STAGE_DATABASE_SPACE, &mut collector, |c| {
                scan_database_space(c, &roots, cancel)
            });
            collector
        });
        let overview = scope.spawn(|| {
            progress.begin(STAGE_OVERVIEW);
            let result = scan_storage_overview(&roots, cancel);
            progress.finish(STAGE_OVERVIEW);
            result
        });

        let mut c = ScanCollector::default();
        let stages: [(&'static str, ScopeScanner); 11] = [
            (STAGE_LEGACY, scan_legacy_residues),
            (STAGE_CODEX_TEMP, scan_codex_temp_files),
            (STAGE_UPDATES, scan_updates_scope),
            (STAGE_PATCH_CACHE, scan_patch_cache_scope),
            (STAGE_TRANSFERS, scan_session_transfers_scope),
            (STAGE_STARTUP_BACKUPS, scan_startup_backups_scope),
            (STAGE_ROTATED_LOGS, scan_rotated_logs),
            (STAGE_PLUGIN_LOGS, scan_plugin_logs_scope),
            (STAGE_CODEX_CACHE, scan_codex_caches),
            (STAGE_CODEX_APP, scan_codex_app_cache),
            (STAGE_REQUEST_LOGS, scan_request_logs_scope),
        ];
        for (name, stage) in stages {
            if cancel.is_cancelled() {
                break;
            }
            run_stage(progress, name, &mut c, |c| stage(c, &roots, cancel));
        }
        let sessions = sessions.join().unwrap_or_default();
        let overview = overview.join().unwrap_or_default();
        (c, sessions, overview)
    });
    if cancel.is_cancelled() {
        return None;
    }
    collector.merge(sessions);
    let (mut overview_roots, overview_unscanned): (Vec<StorageOverviewRoot>, Vec<UnscannedScope>) =
        overview;
    collector.unscanned.extend(overview_unscanned);

    let ScanCollector {
        mut recommended,
        mut manual,
        mut protected,
        unscanned,
        actions,
        action_order,
    } = collector;

    sort_group_items(&mut recommended);
    sort_group_items(&mut manual);
    sort_group_items(&mut protected);

    let cleanable_footprint: Vec<(PathBuf, u64)> = recommended
        .iter()
        .chain(manual.iter())
        .flat_map(|item| item.footprint.iter().cloned())
        .collect();
    attribute_cleanable_bytes(&mut overview_roots, &cleanable_footprint);

    let revealable_paths = collect_revealable_paths(
        &roots,
        recommended
            .iter()
            .chain(manual.iter())
            .chain(protected.iter()),
        &overview_roots,
    );

    let sum = |items: &[CleanupScanItem]| {
        items
            .iter()
            .fold(0u64, |acc, item| acc.saturating_add(item.size_bytes))
    };
    let recommended_total_bytes = sum(&recommended);
    let cleanable_total_bytes = recommended_total_bytes.saturating_add(sum(&manual));
    let protected_total_bytes = protected
        .iter()
        .filter(|item| item.show_size)
        .fold(0u64, |acc, item| acc.saturating_add(item.size_bytes));

    let report = StorageScanReport {
        status: "ok",
        scan_id: scan_id.clone(),
        scanned_at_ms: u64::try_from(timestamp_millis()).unwrap_or(u64::MAX),
        codex_home: roots.codex_home.display().to_string(),
        recommended,
        manual,
        protected,
        unscanned_scopes: unscanned,
        overview: overview_roots,
        cleanable_total_bytes,
        recommended_total_bytes,
        protected_total_bytes,
    };
    let snapshot = ScanSnapshot {
        scan_id,
        roots,
        pinned_roots,
        actions,
        action_order,
        revealable_paths,
    };
    Some((report, snapshot))
}

pub(super) fn managed_root_for(roots: &StorageCleanupRoots, path: &Path) -> Option<PathBuf> {
    roots
        .managed_roots()
        .into_iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
        .cloned()
}

/// 扫描结果中出现的路径（含受保护项与空间概览条目）都可以在文件管理器中查看。
fn collect_revealable_paths<'a>(
    roots: &StorageCleanupRoots,
    items: impl Iterator<Item = &'a CleanupScanItem>,
    overview: &[StorageOverviewRoot],
) -> HashMap<PathBuf, PathBuf> {
    let mut revealable = HashMap::new();
    let mut register = |path: PathBuf| {
        if let Some(root) = managed_root_for(roots, &path) {
            revealable.insert(path, root);
        }
    };
    for root in roots.managed_roots() {
        if fs::metadata(root).is_ok_and(|meta| meta.is_dir()) {
            register(root.clone());
        }
    }
    for item in items {
        item.footprint
            .iter()
            .for_each(|(path, _)| register(path.clone()));
        item.paths
            .iter()
            .for_each(|detail| register(PathBuf::from(&detail.path)));
        item.children
            .iter()
            .for_each(|child| register(PathBuf::from(&child.path)));
        if let Some(meta) = &item.session_meta {
            register(PathBuf::from(&meta.file_path));
        }
    }
    for root in overview {
        root.entries
            .iter()
            .for_each(|entry| register(PathBuf::from(&entry.path)));
    }
    revealable
}

fn scan_updates_scope(c: &mut ScanCollector, roots: &StorageCleanupRoots, cancel: &CancelFlag) {
    let updates_dir = roots.codey_config_dir.join("updates");
    let outcome = match scan_updates_directory(roots, cancel.as_atomic()) {
        Ok(outcome) => outcome,
        Err(error) => return c.io_error("Codey 更新目录", &updates_dir, &error),
    };
    let source_label = format!("Codey 更新目录（{}）", updates_dir.display());
    if !outcome.cleanable_files.is_empty() {
        let details = outcome
            .cleanable_files
            .iter()
            .map(|item| path_detail(&item.path, item.fingerprint.len, None))
            .collect();
        let title = "旧更新安装包和中断下载";
        c.push(
            CleanupScanItem::new(
                "updates",
                CleanupGroupKind::Recommended,
                CleanupCategory::Updates,
                title,
                source_label.clone(),
                format!(
                    "已完成安装的下载副本（不高于当前 v{} 且无待安装/回退引用）或已确认中断的 .download 暂存文件",
                    roots.current_version.trim_start_matches('v')
                ),
                "保留已安装版本，再次使用该安装包需要重新下载",
            )
            .with_details(details, "个文件"),
        );
        c.push_action(
            "updates",
            title,
            CleanupCategory::Updates,
            SnapshotTargetAction::Updates {
                files: outcome.cleanable_files,
                version_dirs: outcome.cleanable_version_dirs,
            },
        );
    }
    if !outcome.protected_entries.is_empty() {
        let root = &roots.codey_config_dir;
        let entries: Vec<_> = outcome
            .protected_entries
            .into_iter()
            .map(|entry| {
                ProtectedDetail::new(
                    path_detail(&entry.path, entry.size_bytes, Some(entry.reason)),
                    entry
                        .overridable
                        .then_some((root.as_path(), ForceGuard::UpdatesIdle)),
                )
            })
            .collect();
        let basis = summarize_details_basis(&entries, "更新文件受保护", "项受保护更新资源");
        c.push_protected(
            CleanupScanItem::new(
                "protected:updates",
                CleanupGroupKind::Protected,
                CleanupCategory::ProtectedResource,
                "受保护的更新文件或待安装包",
                source_label,
                basis,
                "待安装或更新版本的安装包；确认后可手动删除，需要时重新下载，正在下载或安装的部分不会删除",
            ),
            entries,
            "项",
            cancel,
            |_| {},
        );
    }
}

fn scan_patch_cache_scope(c: &mut ScanCollector, roots: &StorageCleanupRoots, cancel: &CancelFlag) {
    const SCOPE: &str = "页面补丁缓存目录";
    let cache_dir = roots.codey_state_dir.join(PATCH_CACHE_SUBDIR);
    match fs::symlink_metadata(&cache_dir) {
        Ok(meta) if is_symlink_or_reparse_point(&meta) => {
            c.push(
                CleanupScanItem::new(
                    "protected:patch-cache-link",
                    CleanupGroupKind::Protected,
                    CleanupCategory::ProtectedResource,
                    "页面补丁缓存",
                    cache_dir.display().to_string(),
                    "补丁缓存目录为符号链接，已拒绝跟随",
                    "保留原状，不计入可清理大小",
                )
                .with_details(vec![path_detail(&cache_dir, 0, None)], "项")
                .without_size(),
            );
            return;
        }
        Ok(meta) if !meta.is_dir() => return,
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => return c.io_error(SCOPE, &cache_dir, &error),
    }

    let entries = match fs::read_dir(&cache_dir) {
        Ok(entries) => entries,
        Err(error) => return c.io_error(SCOPE, &cache_dir, &error),
    };

    let active_snapshot = active_patch_cache_snapshot(&cache_dir);
    let now = SystemTime::now();
    let mut cleanable_files = Vec::<VerifiedFileTarget>::new();
    let mut protected_details = Vec::<ProtectedDetail>::new();
    let state_root = roots.codey_state_dir.as_path();

    for entry in entries {
        if cancel.is_cancelled() {
            return;
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => return c.io_error(SCOPE, &cache_dir, &error),
        };
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                c.io_error("页面补丁缓存文件", &path, &error);
                continue;
            }
        };
        if is_symlink_or_reparse_point(&meta) || !meta.is_file() {
            let linked = is_symlink_or_reparse_point(&meta);
            protected_details.push(ProtectedDetail::new(
                path_detail(&path, 0, Some("包含链接或未知子目录，保留原状".to_string())),
                (!linked).then_some((state_root, ForceGuard::None)),
            ));
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if active_snapshot.active_scan_file.as_deref() == Some(path.as_path()) {
            protected_details.push(ProtectedDetail::locked(path_detail(
                &path,
                meta.len(),
                Some("安装包资源扫描正在进行，暂不清理该扫描缓存".to_string()),
            )));
            continue;
        }
        if let Some(base_key) = is_recognized_cache_file(&name) {
            cleanable_files.push(VerifiedFileTarget {
                path,
                fingerprint: FileFingerprint::from_metadata(&meta),
                base_key: Some(base_key),
            });
            continue;
        }
        if is_recognized_cache_temp_file(&name) {
            let in_flight = meta
                .modified()
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_none_or(|age| age < PATCH_CACHE_TEMP_GRACE);
            if in_flight {
                protected_details.push(ProtectedDetail::locked(path_detail(
                    &path,
                    meta.len(),
                    Some("补丁缓存原子写临时文件仍在保留窗口内（可能正在写入）".to_string()),
                )));
            } else {
                cleanable_files.push(VerifiedFileTarget {
                    path,
                    fingerprint: FileFingerprint::from_metadata(&meta),
                    base_key: None,
                });
            }
            continue;
        }
        protected_details.push(ProtectedDetail::forceable(
            path_detail(
                &path,
                meta.len(),
                Some("文件名不属于已知 Codey 页面补丁缓存格式".to_string()),
            ),
            state_root,
            ForceGuard::None,
        ));
    }

    let source_label = format!("页面补丁缓存目录（{}）", cache_dir.display());
    if !cleanable_files.is_empty() {
        cleanable_files.sort_by(|a, b| a.path.cmp(&b.path));
        let details = cleanable_files
            .iter()
            .map(|f| path_detail(&f.path, f.fingerprint.len, None))
            .collect();
        c.push(
            CleanupScanItem::new(
                "patch-cache",
                CleanupGroupKind::Recommended,
                CleanupCategory::PatchCache,
                "页面补丁缓存",
                source_label.clone(),
                "Codey 能识别、可按需重建的缓存条目，清理时与后台缓存读写协调",
                "下次访问时重新生成，首次加载可能稍慢",
            )
            .with_details(details, "个缓存文件"),
        );
        c.push_action(
            "patch-cache",
            "页面补丁缓存",
            CleanupCategory::PatchCache,
            SnapshotTargetAction::PatchCache {
                cache_dir,
                files: cleanable_files,
            },
        );
    }

    if !protected_details.is_empty() {
        let basis =
            summarize_details_basis(&protected_details, "补丁缓存正在写入", "个受保护缓存项");
        c.push_protected(
            CleanupScanItem::new(
                "protected:patch-cache",
                CleanupGroupKind::Protected,
                CleanupCategory::ProtectedResource,
                "正在写入或未识别的补丁缓存文件",
                source_label,
                basis,
                "正在写入的文件保留；未识别的文件确认后可手动删除",
            ),
            protected_details,
            "个文件",
            cancel,
            |_| {},
        );
    }
}

fn scan_session_transfers_scope(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let transfer_dir = roots.codex_home.join("tmp/codey-session-transfers");
    let entries = match inspect_transfer_files_readonly(&roots.codex_home, cancel.as_atomic()) {
        Ok(entries) => entries,
        Err(error) => return c.io_error("会话传输暂存目录", &transfer_dir, &error),
    };
    let mut cleanable_files = Vec::<VerifiedFileTarget>::new();
    let mut protected_details = Vec::<ProtectedDetail>::new();
    for entry in entries {
        match entry.status {
            SessionTransferFileStatus::CleanableStale { fingerprint, .. } => {
                cleanable_files.push(VerifiedFileTarget {
                    path: entry.path,
                    fingerprint,
                    base_key: None,
                });
            }
            SessionTransferFileStatus::ProtectedInUse { reason, size_bytes } => {
                protected_details.push(ProtectedDetail::locked(path_detail(
                    &entry.path,
                    size_bytes,
                    Some(reason),
                )));
            }
            SessionTransferFileStatus::ProtectedUnverified { reason, size_bytes } => {
                protected_details.push(ProtectedDetail::forceable(
                    path_detail(&entry.path, size_bytes, Some(reason)),
                    &roots.codex_home,
                    ForceGuard::None,
                ));
            }
        }
    }

    let source_label = format!("会话传输目录（{}）", transfer_dir.display());
    if !cleanable_files.is_empty() {
        let title = "会话导入和导出暂存文件";
        let details = cleanable_files
            .iter()
            .map(|f| path_detail(&f.path, f.fingerprint.len, None))
            .collect();
        c.push(
            CleanupScanItem::new(
                "session-transfers",
                CleanupGroupKind::Recommended,
                CleanupCategory::SessionTransfers,
                title,
                source_label.clone(),
                "位于专用传输目录的已知 .part 文件，距最后修改至少 6 小时，且确认传输已结束",
                "清掉残片，保留原始会话和用户已导出的文件",
            )
            .with_details(details, "个文件"),
        );
        c.push_action(
            "session-transfers",
            title,
            CleanupCategory::SessionTransfers,
            SnapshotTargetAction::SessionTransfers {
                files: cleanable_files,
            },
        );
    }

    if !protected_details.is_empty() {
        let basis =
            summarize_details_basis(&protected_details, "暂存文件仍在使用", "个受保护暂存项");
        c.push_protected(
            CleanupScanItem::new(
                "protected:session-transfers",
                CleanupGroupKind::Protected,
                CleanupCategory::ProtectedResource,
                "使用中或待核实的会话传输暂存文件",
                source_label,
                basis,
                "传输进行中或未满 6 小时的文件保留；无法识别的文件确认后可手动删除",
            ),
            protected_details,
            "个文件",
            cancel,
            |_| {},
        );
    }
}

fn scan_startup_backups_scope(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    cancel: &CancelFlag,
) {
    let backup_root = roots.codey_config_dir.join("codex-backups");
    let entries = match inspect_startup_backups_at(&roots.codey_config_dir, cancel.as_atomic()) {
        Ok(entries) => entries,
        Err(error) => return c.io_error("启动配置备份目录", &backup_root, &error),
    };
    if cancel.is_cancelled() {
        return;
    }
    let mut sub_items = Vec::<CleanupSubItem>::new();
    let mut cleanable_details = Vec::<CleanupPathDetail>::new();
    let mut child_ids = Vec::<String>::new();
    let mut protected_details = Vec::<ProtectedDetail>::new();

    for entry in entries {
        match entry.state {
            StartupBackupDirState::Cleanable {
                timestamp_ms,
                files,
                size_bytes,
            } => {
                let sub_id = format!("startup-backup:{}", entry.dir_name);
                sub_items.push(CleanupSubItem {
                    id: sub_id.clone(),
                    title: format!("启动配置备份 · {}", entry.dir_name),
                    path: entry.path.display().to_string(),
                    count: files.len(),
                    count_unit: "个文件",
                    size_bytes,
                    created_at_ms: u64::try_from(timestamp_ms).ok(),
                });
                cleanable_details.push(path_detail(
                    &entry.path,
                    size_bytes,
                    Some(format!("包含 {} 个配置文件副本", files.len())),
                ));
                child_ids.push(sub_id.clone());
                c.push_action(
                    &sub_id,
                    format!("旧启动配置备份（{}）", entry.dir_name),
                    CleanupCategory::StartupBackups,
                    SnapshotTargetAction::StartupBackupSingle {
                        backup_dir: entry.path,
                        expected_files: files,
                    },
                );
            }
            StartupBackupDirState::Protected {
                reason,
                size_bytes,
                overridable,
            } => {
                protected_details.push(ProtectedDetail::new(
                    path_detail(&entry.path, size_bytes, Some(reason)),
                    overridable.then_some((
                        roots.codey_config_dir.as_path(),
                        ForceGuard::StartupBackupUnreferenced,
                    )),
                ));
            }
        }
    }

    let source_label = format!("Codey 启动备份目录（{}）", backup_root.display());
    if !sub_items.is_empty() {
        sub_items.sort_by(|a, b| {
            b.size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| b.id.cmp(&a.id))
        });
        let mut item = CleanupScanItem::new(
            "startup-backups",
            CleanupGroupKind::Manual,
            CleanupCategory::StartupBackups,
            "旧启动配置备份",
            source_label.clone(),
            "超出最近五份启动备份保留数量，且没有恢复流程引用（Codey 自身的三份滚动配置备份保留原策略）",
            "失去从所选旧副本恢复启动配置的能力",
        )
        .with_details(cleanable_details, "份备份");
        item.children = sub_items;
        c.push(item);
        c.push_action(
            "startup-backups",
            "旧启动配置备份",
            CleanupCategory::StartupBackups,
            SnapshotTargetAction::Group { child_ids },
        );
    }

    if !protected_details.is_empty() {
        let has_lease_ref = protected_details.iter().any(|entry| {
            entry
                .detail
                .note
                .as_deref()
                .is_some_and(|note| note.contains("恢复流程"))
        });
        let basis = if has_lease_ref {
            "包含恢复流程正在依赖的启动备份及最近保留的 5 份启动配置备份"
        } else {
            "继续保留最近五份启动配置备份及受保护项"
        };
        c.push_protected(
            CleanupScanItem::new(
                "protected:startup-backups",
                CleanupGroupKind::Protected,
                CleanupCategory::ProtectedResource,
                "保留中的启动配置备份",
                source_label,
                basis,
                "恢复流程正在依赖的备份始终保留；最近保留的备份确认后可手动删除，会失去对应的回退能力",
            ),
            protected_details,
            "份备份",
            cancel,
            |_| {},
        );
    }
    if !cancel.is_cancelled() {
        scan_codex_config_backups(c, roots, cancel);
    }
}

fn scan_plugin_logs_scope(c: &mut ScanCollector, roots: &StorageCleanupRoots, cancel: &CancelFlag) {
    let plugins_root = roots.codey_state_dir.join("codey-plugins");
    let entries = match inspect_logs_for_cleanup(&plugins_root) {
        Ok(entries) => entries,
        Err(reason) => return c.unscanned("Codey 插件日志目录", &plugins_root, reason),
    };
    for entry in entries {
        if cancel.is_cancelled() {
            return;
        }
        let log_dir = entry.plugin_dir.join("logs");
        let title = format!("插件诊断日志 · {}", entry.plugin_name);
        let source_label = format!(
            "插件 {} 日志目录（{}）",
            entry.plugin_name,
            log_dir.display()
        );
        match entry.scan {
            Ok(PluginLogScanState::Empty) => {}
            Ok(PluginLogScanState::Cleanable(files)) => {
                let item_id = format!("plugin-logs:{}", entry.plugin_id);
                let details = files
                    .into_iter()
                    .map(|f| path_detail(&f.path, f.size_bytes, None))
                    .collect();
                c.push(
                    CleanupScanItem::new(
                        item_id.clone(),
                        CleanupGroupKind::Manual,
                        CleanupCategory::PluginLogs,
                        title.clone(),
                        source_label,
                        "取得该插件日志写入锁后，清空当前及上一份轮转日志",
                        "失去该插件的历史排障记录，保留插件、配置和数据",
                    )
                    .with_details(details, "个日志文件"),
                );
                c.push_action(
                    &item_id,
                    title,
                    CleanupCategory::PluginLogs,
                    SnapshotTargetAction::PluginLogs {
                        plugin_id: entry.plugin_id,
                        plugin_name: entry.plugin_name,
                    },
                );
            }
            Ok(PluginLogScanState::Busy(files)) => {
                let details = if files.is_empty() {
                    vec![path_detail(
                        &log_dir,
                        0,
                        Some("日志锁正被插件进程持有".to_string()),
                    )]
                } else {
                    files
                        .into_iter()
                        .map(|f| {
                            path_detail(
                                &f.path,
                                f.size_bytes,
                                Some("日志正在写入持锁中".to_string()),
                            )
                        })
                        .collect()
                };
                c.push(
                    CleanupScanItem::new(
                        format!("protected:plugin-logs:{}", entry.plugin_id),
                        CleanupGroupKind::Protected,
                        CleanupCategory::ProtectedResource,
                        title,
                        source_label,
                        "插件当前持有日志写入锁，正在写入诊断日志",
                        "进程持锁期间禁用清空，可在任务结束后重新扫描",
                    )
                    .with_details(details, "个日志文件"),
                );
            }
            Err(reason) => {
                c.push(
                    CleanupScanItem::new(
                        format!("protected:plugin-logs-err:{}", entry.plugin_id),
                        CleanupGroupKind::Protected,
                        CleanupCategory::ProtectedResource,
                        title,
                        entry.plugin_dir.display().to_string(),
                        reason,
                        "无法确认日志路径安全，已保护跳过",
                    )
                    .with_details(vec![path_detail(&entry.plugin_dir, 0, None)], "项")
                    .without_size(),
                );
            }
        }
    }
    if !cancel.is_cancelled() {
        scan_uninstalled_plugin_data(c, roots, cancel);
    }
}

fn scan_request_logs_scope(
    c: &mut ScanCollector,
    roots: &StorageCleanupRoots,
    _cancel: &CancelFlag,
) {
    let inspection = match inspect_route_request_log_files(&roots.codey_state_dir) {
        Ok(inspection) => inspection,
        Err(reason) => return c.unscanned("本地请求日志目录", &roots.codey_state_dir, reason),
    };
    let title = "全部本地请求日志";
    let source_label = format!("Codey 状态目录（{}）", roots.codey_state_dir.display());
    if !inspection.linked_paths.is_empty() {
        let details = inspection
            .linked_paths
            .iter()
            .map(|p| {
                path_detail(
                    p,
                    0,
                    Some("包含符号链接或非普通文件，已拒绝跟随".to_string()),
                )
            })
            .collect();
        c.push(
            CleanupScanItem::new(
                "protected:request-logs",
                CleanupGroupKind::Protected,
                CleanupCategory::ProtectedResource,
                title,
                source_label,
                "检测到请求日志路径包含链接或异常文件类型，已禁止清理",
                "请核查状态目录后重试",
            )
            .with_details(details, "个文件")
            .without_size(),
        );
        return;
    }
    let total_bytes: u64 = inspection.files.iter().map(|f| f.size_bytes).sum();
    if total_bytes == 0 || !inspection.has_records {
        return;
    }
    let details = inspection
        .files
        .iter()
        .map(|f| path_detail(&f.path, f.size_bytes, None))
        .collect();
    c.push(
        CleanupScanItem::new(
            "request-logs",
            CleanupGroupKind::Manual,
            CleanupCategory::RequestLogs,
            title,
            source_label,
            "作为一个整体清理；沿用现有流程停止日志写入，清理完成后按原设置恢复采集",
            "请求明细及依赖它们的历史用量、速度和错误统计一并清空",
        )
        .with_details(details, "个日志文件"),
    );
    c.push_action(
        "request-logs",
        title,
        CleanupCategory::RequestLogs,
        SnapshotTargetAction::RequestLogs,
    );
}

const PREVIEW_SCAN_BYTES: u64 = 2 * 1024 * 1024;
const PREVIEW_CHARS: usize = 60;

/// 读取会话正文开头部分，取第一条用户输入作为预览。
fn first_user_message(path: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader, Read};
    let file = fs::File::open(path).ok()?;
    let reader = BufReader::new(file.take(PREVIEW_SCAN_BYTES));
    for line in reader.lines() {
        let line = line.ok()?;
        if !line.contains("\"user_message\"") {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(&line).ok()?;
        let payload = value.get("payload")?;
        if payload.get("type").and_then(serde_json::Value::as_str) != Some("user_message") {
            continue;
        }
        let text = payload
            .get("message")
            .and_then(serde_json::Value::as_str)?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if text.is_empty() {
            continue;
        }
        let mut preview: String = text.chars().take(PREVIEW_CHARS).collect();
        if text.chars().count() > PREVIEW_CHARS {
            preview.push('…');
        }
        return Some(preview);
    }
    None
}

/// 会话与索引只读核对（永不自动清理或删除）。
fn scan_sessions_audit(c: &mut ScanCollector, roots: &StorageCleanupRoots, cancel: &CancelFlag) {
    let audit = match inspect_sessions_readonly(&roots.codex_home, cancel.as_atomic()) {
        Ok(audit) => audit,
        Err(error) => {
            return c.unscanned(
                "Codex 会话与索引目录",
                &roots.codex_home,
                format!("{error:#}"),
            );
        }
    };
    if cancel.is_cancelled() {
        return;
    }
    // Codex 会话表或索引里仍有记录的正文属于现存会话，只能查看不能删除。
    let registered = KnownThreads::load_registered(&roots.codex_home).ok();
    for (idx, orphan) in audit.orphan_rollouts.into_iter().enumerate() {
        let scope_kind = if orphan.archived {
            "归档会话"
        } else {
            "普通会话"
        };
        let deletable = registered
            .as_ref()
            .is_some_and(|known| !known.contains(&orphan.session_id));
        let mut detail = path_detail(
            &orphan.file_path,
            orphan.size_bytes,
            orphan
                .project
                .as_ref()
                .map(|proj| format!("所属项目：{proj}")),
        );
        if !deletable {
            detail.note = Some("Codex 会话表仍记录该会话，或无法确认会话登记状态".to_string());
        }
        let preview = first_user_message(&orphan.file_path);
        let title = match &preview {
            Some(text) => format!("未登记的会话 · {text}"),
            None => format!("未登记的会话 · {}", orphan.session_id),
        };
        let meta = OrphanSessionMeta {
            session_id: orphan.session_id.clone(),
            project: orphan.project,
            last_active_ms: orphan.last_active_ms,
            file_path: orphan.file_path.display().to_string(),
            archived: orphan.archived,
            preview,
        };
        c.push_protected(
            CleanupScanItem::new(
                format!("protected:orphan-session:{idx}:{}", orphan.session_id),
                CleanupGroupKind::Protected,
                CleanupCategory::OrphanSessionRollout,
                title,
                format!("Codex {scope_kind}目录"),
                "会话正文文件里的会话 ID（包括文件名中的所属会话）既不在 Codex 会话表中，也不在会话索引中，Codex 会话列表里看不到它；属于现存会话的历史分段已排除",
                "常见于导入中断、索引损坏或其他工具写入；这可能是该会话唯一的副本，确认不需要后再手动删除",
            ),
            vec![ProtectedDetail::new(
                detail,
                deletable.then(|| {
                    (
                        roots.codex_home.as_path(),
                        ForceGuard::SessionUnregistered(orphan.session_id.clone()),
                    )
                }),
            )],
            "个会话文件",
            cancel,
            |item| item.session_meta = Some(meta),
        );
    }

    if audit.missing_rollout_index_entries > 0 {
        let index_path = roots.codex_home.join("session_index.jsonl");
        let mut item = CleanupScanItem::new(
            "protected:missing-rollout-index",
            CleanupGroupKind::Protected,
            CleanupCategory::MissingRolloutIndex,
            "会话索引与正文记录不一致",
            format!("会话索引（{}）", index_path.display()),
            "索引中有条目但找不到对应会话正文，交由现有的启动维护流程核对",
            "按条目数提示，不折算成可释放空间，也不在此页面直接改写索引",
        )
        .with_details(
            vec![path_detail(
                &index_path,
                0,
                Some(format!(
                    "{} 条索引缺少磁盘会话正文",
                    audit.missing_rollout_index_entries
                )),
            )],
            "条索引",
        )
        .without_size();
        item.count = audit.missing_rollout_index_entries;
        c.push(item);
    }

    if !audit.linked_session_paths.is_empty() {
        let details = audit
            .linked_session_paths
            .iter()
            .map(|p| {
                path_detail(
                    p,
                    0,
                    Some("会话目录内检测到符号链接，已跳过跟随".to_string()),
                )
            })
            .collect();
        c.push(
            CleanupScanItem::new(
                "protected:session-links",
                CleanupGroupKind::Protected,
                CleanupCategory::ProtectedResource,
                "会话目录中的链接条目",
                format!("Codex 数据目录（{}）", roots.codex_home.display()),
                "检测到符号链接或重解析点，按规则不跟随外部链接",
                "保留原状，不计入可清理空间",
            )
            .with_details(details, "项")
            .without_size(),
        );
    }
}
