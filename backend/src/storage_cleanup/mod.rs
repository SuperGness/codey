//! Codey 存储清理核心模块：负责受管理目录的纯只读可取消扫描、预览快照指纹固定，
//! 以及确认后的复核永久删除（不跟随链接、跳过变化与占用项、按实际释放字节计量）。

mod codex_app;
mod codex_threads;
mod executor;
mod extra_scopes;
mod overview;
mod scanner;
mod session_audit;
#[cfg(all(test, feature = "unit-tests"))]
mod tests;
#[cfg(all(test, feature = "unit-tests"))]
pub(crate) use tests::write_runtime_copy;
mod tree;
mod updates_cleaner;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::fs_util::FileFingerprint;

pub(crate) use codex_app::default_codex_app_dirs;
#[cfg(all(test, feature = "unit-tests"))]
pub(crate) use executor::execute_storage_cleanup;
pub(crate) use executor::{
    RequestLogClearBackend, execute_storage_cleanup_with_options, reveal_verified_storage_path,
};
#[cfg(all(test, feature = "unit-tests"))]
pub(crate) use scanner::scan_storage_cleanup;
pub(crate) use scanner::scan_storage_cleanup_with_progress;

/// 单项在扫描报告中最多内联返回的具体路径条数；完整目标清单保存在后端 `ScanSnapshot` 中。
pub(crate) const MAX_INLINE_PATHS_PER_ITEM: usize = 50;

#[derive(Clone, Debug, Default)]
pub(crate) struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub(crate) fn as_atomic(&self) -> &AtomicBool {
        &self.0
    }
}

/// 扫描进度：阶段可并行执行，`running` 记录当前仍在进行的阶段名称。
#[derive(Debug, Default)]
pub(crate) struct ScanProgress {
    total: AtomicUsize,
    completed: AtomicUsize,
    running: Mutex<Vec<&'static str>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScanProgressSnapshot {
    pub total: usize,
    pub completed: usize,
    pub running: Vec<&'static str>,
}

impl ScanProgress {
    pub(crate) fn set_total(&self, total: usize) {
        self.total.store(total, Ordering::Release);
    }

    pub(crate) fn begin(&self, stage: &'static str) {
        if let Ok(mut running) = self.running.lock() {
            running.push(stage);
        }
    }

    pub(crate) fn finish(&self, stage: &'static str) {
        if let Ok(mut running) = self.running.lock()
            && let Some(index) = running.iter().position(|name| *name == stage)
        {
            running.remove(index);
        }
        self.completed.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn snapshot(&self) -> ScanProgressSnapshot {
        ScanProgressSnapshot {
            total: self.total.load(Ordering::Acquire),
            completed: self.completed.load(Ordering::Acquire),
            running: self
                .running
                .lock()
                .map(|running| running.clone())
                .unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct StorageCleanupRoots {
    pub codex_home: PathBuf,
    pub codey_config_dir: PathBuf,
    pub codey_state_dir: PathBuf,
    /// Codey 在 Windows 上保存的 Codex CLI 运行副本目录。
    pub codey_runtime_dir: Option<PathBuf>,
    /// Codex 桌面应用的 Electron 数据目录、缓存目录与日志目录；不存在或无法识别时为 `None`。
    pub codex_app_data_dir: Option<PathBuf>,
    pub codex_app_cache_dir: Option<PathBuf>,
    pub codex_bundle_cache_dir: Option<PathBuf>,
    pub codex_app_logs_dir: Option<PathBuf>,
    /// 早期独立 `~/.codey` 遗留目录，不存在或与当前受管目录重合时为 `None`。
    pub legacy_codey_dir: Option<PathBuf>,
    pub current_version: String,
    pub available_update_version: Option<String>,
    pub shutting_down_for_update: bool,
}

impl StorageCleanupRoots {
    pub(crate) fn managed_roots(&self) -> Vec<&PathBuf> {
        let mut roots = vec![
            &self.codex_home,
            &self.codey_config_dir,
            &self.codey_state_dir,
        ];
        for extra in [
            self.codey_runtime_dir.as_ref(),
            self.codex_app_data_dir.as_ref(),
            self.codex_app_cache_dir.as_ref(),
            self.codex_bundle_cache_dir.as_ref(),
            self.codex_app_logs_dir.as_ref(),
            self.legacy_codey_dir.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !roots.contains(&extra) {
                roots.push(extra);
            }
        }
        roots
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CleanupGroupKind {
    Recommended,
    Manual,
    Protected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CleanupCategory {
    Updates,
    PatchCache,
    SessionTransfers,
    StartupBackups,
    PluginLogs,
    RequestLogs,
    OrphanSessionRollout,
    MissingRolloutIndex,
    LegacyResidue,
    DeletedSessionData,
    DatabaseSpace,
    CodexTempFiles,
    RotatedLogs,
    CodexCache,
    CodexRuntime,
    CodexAppCache,
    ProtectedResource,
}

impl CleanupCategory {
    pub(crate) fn sort_rank(self) -> u8 {
        match self {
            Self::LegacyResidue => 1,
            Self::DeletedSessionData => 2,
            Self::DatabaseSpace => 3,
            Self::CodexTempFiles => 4,
            Self::Updates => 5,
            Self::PatchCache => 6,
            Self::SessionTransfers => 7,
            Self::StartupBackups => 8,
            Self::RotatedLogs => 9,
            Self::PluginLogs => 10,
            Self::CodexCache => 11,
            Self::CodexRuntime => 12,
            Self::CodexAppCache => 13,
            Self::RequestLogs => 14,
            Self::OrphanSessionRollout => 15,
            Self::MissingRolloutIndex => 16,
            Self::ProtectedResource => 17,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CleanupPathDetail {
    pub path: String,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 受保护条目中仍不可删除的路径（正在使用、被引用或包含链接）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CleanupSubItem {
    pub id: String,
    pub title: String,
    pub path: String,
    pub count: usize,
    pub count_unit: &'static str,
    pub size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OrphanSessionMeta {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_active_ms: Option<u64>,
    pub file_path: String,
    pub archived: bool,
    /// 会话中第一条用户消息的开头，帮助判断这个会话是否还需要。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UnscannedScope {
    pub scope: String,
    pub path: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CleanupScanItem {
    pub id: String,
    pub group: CleanupGroupKind,
    pub category: CleanupCategory,
    pub title: String,
    pub source_label: String,
    pub basis: String,
    pub impact: String,
    pub count: usize,
    pub count_unit: &'static str,
    pub size_bytes: u64,
    pub show_size: bool,
    pub selectable: bool,
    pub default_selected: bool,
    pub paths: Vec<CleanupPathDetail>,
    pub paths_truncated_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<CleanupSubItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_meta: Option<OrphanSessionMeta>,
    /// 受保护条目中是否有用户确认后可以强制删除的部分，以及这部分的大小。
    #[serde(default)]
    pub overridable: bool,
    #[serde(default)]
    pub overridable_bytes: u64,
    /// 截断前的完整路径与大小，仅用于后端登记可查看位置和空间概览归属，不返回前端。
    #[serde(skip)]
    pub footprint: Vec<(PathBuf, u64)>,
}

impl CleanupScanItem {
    pub(crate) fn new(
        id: impl Into<String>,
        group: CleanupGroupKind,
        category: CleanupCategory,
        title: impl Into<String>,
        source_label: impl Into<String>,
        basis: impl Into<String>,
        impact: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            group,
            category,
            title: title.into(),
            source_label: source_label.into(),
            basis: basis.into(),
            impact: impact.into(),
            count: 0,
            count_unit: "项",
            size_bytes: 0,
            show_size: true,
            selectable: group != CleanupGroupKind::Protected,
            default_selected: group == CleanupGroupKind::Recommended,
            paths: Vec::new(),
            paths_truncated_count: 0,
            children: Vec::new(),
            session_meta: None,
            overridable: false,
            overridable_bytes: 0,
            footprint: Vec::new(),
        }
    }

    /// 以完整路径明细填充数量、大小与内联路径（按大小截断到前若干条）。
    pub(crate) fn with_details(
        mut self,
        details: Vec<CleanupPathDetail>,
        count_unit: &'static str,
    ) -> Self {
        self.count = details.len();
        self.count_unit = count_unit;
        self.size_bytes = details
            .iter()
            .fold(0u64, |sum, detail| sum.saturating_add(detail.size_bytes));
        self.footprint = details
            .iter()
            .map(|detail| (PathBuf::from(&detail.path), detail.size_bytes))
            .collect();
        let (paths, truncated) = scanner::build_capped_path_details(details);
        self.paths = paths;
        self.paths_truncated_count = truncated;
        self
    }

    pub(crate) fn without_size(mut self) -> Self {
        self.show_size = false;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageOverviewEntry {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub file_count: u64,
    pub is_dir: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub cleanable_bytes: u64,
    /// 条目实际包含的顶层路径（主库与 WAL 等附属文件），仅用于后端归属计算。
    #[serde(skip)]
    pub members: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageOverviewRoot {
    pub id: String,
    pub label: String,
    pub path: String,
    pub total_bytes: u64,
    pub cleanable_bytes: u64,
    pub entries: Vec<StorageOverviewEntry>,
    pub other_entries_count: usize,
    pub other_entries_bytes: u64,
    pub incomplete: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageScanReport {
    pub status: &'static str,
    pub scan_id: String,
    pub scanned_at_ms: u64,
    pub codex_home: String,
    pub recommended: Vec<CleanupScanItem>,
    pub manual: Vec<CleanupScanItem>,
    pub protected: Vec<CleanupScanItem>,
    pub unscanned_scopes: Vec<UnscannedScope>,
    pub overview: Vec<StorageOverviewRoot>,
    pub cleanable_total_bytes: u64,
    pub recommended_total_bytes: u64,
    pub protected_total_bytes: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct VerifiedFileTarget {
    pub path: PathBuf,
    pub fingerprint: FileFingerprint,
    pub base_key: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum SnapshotTargetAction {
    Updates {
        files: Vec<VerifiedFileTarget>,
        version_dirs: Vec<PathBuf>,
    },
    PatchCache {
        cache_dir: PathBuf,
        files: Vec<VerifiedFileTarget>,
    },
    SessionTransfers {
        files: Vec<VerifiedFileTarget>,
    },
    StartupBackupSingle {
        backup_dir: PathBuf,
        expected_files: Vec<(PathBuf, FileFingerprint)>,
    },
    /// 父级分组：执行时展开为快照内已登记的全部子项。
    Group {
        child_ids: Vec<String>,
    },
    /// 受管目录内的文件或目录树：逐个文件复核指纹后删除，再自底向上移除已清空的目录。
    ManagedTrees {
        root: PathBuf,
        targets: Vec<TreeTarget>,
        lock_file: Option<PathBuf>,
    },
    /// Codex 线程历史库中已不属于任何会话的记录：执行前重新核对会话来源，删除后回收空闲页。
    OrphanThreadHistory {
        db: PathBuf,
        identity: FileFingerprint,
        thread_ids: Vec<String>,
    },
    /// Codex 会话状态库与附属库中的僵尸会话/孤立子代理记录：执行前重新核对存活来源，删除后整理空间。
    OrphanStateThreads {
        db: PathBuf,
        identity: FileFingerprint,
        thread_ids: Vec<String>,
    },
    /// 用户确认后强制删除受保护条目中可删除的部分；每个目标执行前重新检查其保护条件。
    ForceTrees {
        targets: Vec<ForceTarget>,
    },
    /// 回收受管 SQLite 数据库中的空闲页与膨胀 WAL，不改动任何业务记录。
    CompactDatabase {
        root: PathBuf,
        db: PathBuf,
        identity: FileFingerprint,
    },
    /// 与写入器或模块锁协调后将当前活跃日志截断为空，不破坏正在运行的写句柄。
    TruncateActiveLog {
        kind: ActiveLogKind,
        root: PathBuf,
        path: PathBuf,
    },
    PluginLogs {
        plugin_id: String,
        plugin_name: String,
    },
    RequestLogs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActiveLogKind {
    Diagnostic,
    Error,
    SubagentTrace,
}

#[derive(Clone, Debug)]
pub(crate) struct TreeTarget {
    pub path: PathBuf,
    pub is_dir: bool,
    /// 所属进程运行期间持有的锁文件；删除前能独占说明进程已退出。
    pub guard_lock: Option<PathBuf>,
    pub files: Vec<(PathBuf, FileFingerprint)>,
    pub dirs: Vec<PathBuf>,
    pub size_bytes: u64,
}

/// 强制删除前需要重新确认的条件，防止扫描后状态变化时误删仍在使用的内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ForceGuard {
    None,
    /// 更新没有在下载或安装。
    UpdatesIdle,
    /// 启动配置备份没有被恢复流程引用，删除期间持有运行时配置锁。
    StartupBackupUnreferenced,
    /// 会话仍未登记到 Codex 会话表或会话索引。
    SessionUnregistered(Vec<String>),
}

#[derive(Clone, Debug)]
pub(crate) struct ForceTarget {
    pub root: PathBuf,
    pub target: TreeTarget,
    pub guard: ForceGuard,
}

#[derive(Clone, Debug)]
pub(crate) struct SnapshotActionEntry {
    pub id: String,
    pub title: String,
    pub category: CleanupCategory,
    pub action: SnapshotTargetAction,
}

/// 扫描时固定下来的受管根目录身份：支持根目录自身为符号链接/Windows Junction，
/// 执行清理或查看位置前核对其真实目录指向未发生 TOCTOU 变更。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PinnedManagedRoot {
    pub canonical: Option<PathBuf>,
    pub link_target: Option<PathBuf>,
    pub identity: FileFingerprint,
}

impl PinnedManagedRoot {
    pub(crate) fn capture(root: &Path) -> Option<Self> {
        let meta = std::fs::metadata(root).ok()?;
        if !meta.is_dir() {
            return None;
        }
        let link_target = std::fs::symlink_metadata(root)
            .ok()
            .filter(crate::fs_util::is_symlink_or_reparse_point)
            .and_then(|_| std::fs::read_link(root).ok());
        Some(Self {
            canonical: std::fs::canonicalize(root).ok(),
            link_target,
            identity: FileFingerprint::from_metadata(&meta),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ScanSnapshot {
    pub scan_id: String,
    pub roots: StorageCleanupRoots,
    pub pinned_roots: HashMap<PathBuf, PinnedManagedRoot>,
    pub actions: HashMap<String, SnapshotActionEntry>,
    pub action_order: Vec<String>,
    pub revealable_paths: HashMap<PathBuf, PathBuf>,
}

impl ScanSnapshot {
    pub(crate) fn verify_root(&self, root: &Path) -> Result<(), String> {
        let Some(pinned) = self.pinned_roots.get(root) else {
            return Err(format!(
                "受管理根目录未在本次扫描中核验：{}",
                root.display()
            ));
        };
        let meta = match std::fs::metadata(root) {
            Ok(meta) => meta,
            // 根目录整体已不存在时，交由下游逐级核验按 NotFound 归类跳过。
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("无法核验受管理根目录 {}：{error}", root.display())),
        };
        if !meta.is_dir() {
            return Err(format!("受管理根目录已不再是有效目录：{}", root.display()));
        }
        if !FileFingerprint::from_metadata(&meta).same_identity(&pinned.identity) {
            return Err(format!("扫描后受管理根目录指向已变化：{}", root.display()));
        }
        if let Some(expected_canonical) = &pinned.canonical {
            if std::fs::canonicalize(root).ok().as_ref() != Some(expected_canonical) {
                return Err(format!("扫描后受管理根目录指向已变化：{}", root.display()));
            }
        } else {
            let current_link_target = std::fs::symlink_metadata(root)
                .ok()
                .filter(crate::fs_util::is_symlink_or_reparse_point)
                .and_then(|_| std::fs::read_link(root).ok());
            if current_link_target != pinned.link_target {
                return Err(format!("扫描后受管理根目录指向已变化：{}", root.display()));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExecutionItemOutcome {
    pub id: String,
    pub category: CleanupCategory,
    pub title: String,
    pub freed_bytes: u64,
    pub affected_count: usize,
    pub paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageCleanupExecutionReport {
    pub status: &'static str,
    pub scan_id: String,
    pub actual_freed_bytes: u64,
    pub cleaned: Vec<ExecutionItemOutcome>,
    pub skipped: Vec<ExecutionItemOutcome>,
    pub failed: Vec<ExecutionItemOutcome>,
}
