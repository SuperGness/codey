use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::codex_threads::{
    DatabaseOutcome, compact_database, delete_orphan_history, delete_orphan_state_threads,
    registered_database_ids, session_index_ids,
};
use super::tree::{TreeDeleteOutcome, delete_tree};
use super::updates_cleaner::update_activity_blocks;
use super::updates_cleaner::{
    SingleUpdateDeleteResult, delete_verified_update_file, try_remove_empty_version_dirs,
};
use super::{
    ActiveLogKind, ExecutionItemOutcome, ForceGuard, ForceTarget, MAX_INLINE_PATHS_PER_ITEM,
    ScanSnapshot, SnapshotActionEntry, SnapshotTargetAction, StorageCleanupExecutionReport,
    StorageCleanupRoots, TreeTarget, VerifiedFileTarget,
};
use crate::codex_config::{
    StartupBackupDeleteOutcome, delete_verified_startup_backup_at, with_startup_backup_unreferenced,
};
use crate::codey_plugins::{clear_logs_for_cleanup, logs::PluginLogClearOutcome};
use crate::fs_util::{FileFingerprint, ensure_managed_non_symlink_path};
use crate::renderer_asset_patch::with_coordinated_patch_cache_cleanup;
use crate::route_request_log::RouteRequestLogClearResult;
use crate::session_transfer::{DeleteTransferOutcome, delete_verified_transfer_file};

pub(crate) trait RequestLogClearBackend: Send + Sync {
    fn clear_all_request_logs(&self, roots: &StorageCleanupRoots) -> RouteRequestLogClearResult;
}

fn cap_outcome_paths(mut paths: Vec<String>) -> Vec<String> {
    paths.sort();
    if paths.len() > MAX_INLINE_PATHS_PER_ITEM {
        paths.truncate(MAX_INLINE_PATHS_PER_ITEM);
    }
    paths
}

#[cfg(all(test, feature = "unit-tests"))]
pub(crate) fn execute_storage_cleanup(
    snapshot: ScanSnapshot,
    selected_item_ids: &[String],
    request_log_backend: &dyn RequestLogClearBackend,
) -> StorageCleanupExecutionReport {
    execute_storage_cleanup_with_options(snapshot, selected_item_ids, request_log_backend, false)
}

/// `confirmed_protected` 为 false 时忽略所有受保护条目的强制删除请求。
pub(crate) fn execute_storage_cleanup_with_options(
    snapshot: ScanSnapshot,
    selected_item_ids: &[String],
    request_log_backend: &dyn RequestLogClearBackend,
    confirmed_protected: bool,
) -> StorageCleanupExecutionReport {
    // 展开父级分组 ID（例如用户勾选整个 `startup-backups` 时展开为其下确认的全部子项），去重且保序。
    let requested_set: HashSet<&str> = selected_item_ids.iter().map(String::as_str).collect();
    let mut expanded_ids = HashSet::<String>::new();
    for raw_id in &requested_set {
        if let Some(entry) = snapshot.actions.get(*raw_id) {
            match &entry.action {
                SnapshotTargetAction::ForceTrees { .. } if !confirmed_protected => {}
                SnapshotTargetAction::Group { child_ids } => {
                    for child in child_ids {
                        expanded_ids.insert(child.clone());
                    }
                }
                _ => {
                    expanded_ids.insert((*raw_id).to_string());
                }
            }
        }
    }

    let mut cleaned = Vec::<ExecutionItemOutcome>::new();
    let mut skipped = Vec::<ExecutionItemOutcome>::new();
    let mut failed = Vec::<ExecutionItemOutcome>::new();

    for action_id in &snapshot.action_order {
        if !expanded_ids.contains(action_id) {
            continue;
        }
        let Some(entry) = snapshot.actions.get(action_id) else {
            continue;
        };
        if matches!(entry.action, SnapshotTargetAction::Group { .. }) {
            continue;
        }
        execute_single_entry(
            &snapshot,
            entry,
            request_log_backend,
            &mut cleaned,
            &mut skipped,
            &mut failed,
        );
    }

    let actual_freed_bytes = cleaned
        .iter()
        .fold(0u64, |acc, item| acc.saturating_add(item.freed_bytes));

    StorageCleanupExecutionReport {
        status: "ok",
        scan_id: snapshot.scan_id,
        actual_freed_bytes,
        cleaned,
        skipped,
        failed,
    }
}

fn push_root_verify_skipped(
    entry: &SnapshotActionEntry,
    affected_count: usize,
    paths: Vec<String>,
    reason: String,
    skipped: &mut Vec<ExecutionItemOutcome>,
) {
    skipped.push(ExecutionItemOutcome {
        id: format!("{}:skipped", entry.id),
        category: entry.category,
        title: entry.title.clone(),
        freed_bytes: 0,
        affected_count,
        paths: cap_outcome_paths(paths),
        reason: Some(format!("路径安全核验未通过：{reason}")),
    });
}

fn execute_single_entry(
    snapshot: &ScanSnapshot,
    entry: &SnapshotActionEntry,
    request_log_backend: &dyn RequestLogClearBackend,
    cleaned: &mut Vec<ExecutionItemOutcome>,
    skipped: &mut Vec<ExecutionItemOutcome>,
    failed: &mut Vec<ExecutionItemOutcome>,
) {
    let roots = &snapshot.roots;
    match &entry.action {
        SnapshotTargetAction::Updates {
            files,
            version_dirs,
        } => {
            if let Err(reason) = snapshot.verify_root(&roots.codey_config_dir) {
                let paths = files.iter().map(|t| t.path.display().to_string()).collect();
                push_root_verify_skipped(entry, files.len(), paths, reason, skipped);
                return;
            }
            let mut cleaned_paths = Vec::new();
            let mut cleaned_bytes = 0u64;
            let mut skipped_paths = Vec::new();
            let mut skipped_reasons = Vec::new();
            let mut failed_paths = Vec::new();
            let mut failed_reasons = Vec::new();

            for target in files {
                match delete_verified_update_file(roots, target) {
                    SingleUpdateDeleteResult::Cleaned(bytes) => {
                        cleaned_bytes = cleaned_bytes.saturating_add(bytes);
                        cleaned_paths.push(target.path.display().to_string());
                    }
                    SingleUpdateDeleteResult::Skipped(reason) => {
                        skipped_paths.push(target.path.display().to_string());
                        if !skipped_reasons.contains(&reason) {
                            skipped_reasons.push(reason);
                        }
                    }
                    SingleUpdateDeleteResult::Failed(reason) => {
                        failed_paths.push(target.path.display().to_string());
                        if !failed_reasons.contains(&reason) {
                            failed_reasons.push(reason);
                        }
                    }
                }
            }
            try_remove_empty_version_dirs(roots, version_dirs);

            push_split_file_outcomes(
                entry,
                cleaned_bytes,
                cleaned_paths,
                skipped_paths,
                skipped_reasons,
                failed_paths,
                failed_reasons,
                cleaned,
                skipped,
                failed,
            );
        }
        SnapshotTargetAction::PatchCache { cache_dir, files } => {
            if let Err(reason) = snapshot.verify_root(&roots.codey_state_dir) {
                push_root_verify_skipped(
                    entry,
                    files.len(),
                    vec![cache_dir.display().to_string()],
                    reason,
                    skipped,
                );
                return;
            }
            execute_patch_cache_action(roots, entry, cache_dir, files, cleaned, skipped, failed);
        }
        SnapshotTargetAction::SessionTransfers { files } => {
            if let Err(reason) = snapshot.verify_root(&roots.codex_home) {
                let paths = files.iter().map(|t| t.path.display().to_string()).collect();
                push_root_verify_skipped(entry, files.len(), paths, reason, skipped);
                return;
            }
            let mut cleaned_paths = Vec::new();
            let mut cleaned_bytes = 0u64;
            let mut skipped_paths = Vec::new();
            let mut skipped_reasons = Vec::new();
            let mut failed_paths = Vec::new();
            let mut failed_reasons = Vec::new();

            for target in files {
                match delete_verified_transfer_file(
                    &roots.codex_home,
                    &target.path,
                    &target.fingerprint,
                ) {
                    Ok(DeleteTransferOutcome::Cleaned(bytes)) => {
                        cleaned_bytes = cleaned_bytes.saturating_add(bytes);
                        cleaned_paths.push(target.path.display().to_string());
                    }
                    Ok(DeleteTransferOutcome::Skipped(reason)) => {
                        skipped_paths.push(target.path.display().to_string());
                        if !skipped_reasons.contains(&reason) {
                            skipped_reasons.push(reason);
                        }
                    }
                    Err(error) => {
                        failed_paths.push(target.path.display().to_string());
                        let reason = format!("删除暂存文件失败：{error}");
                        if !failed_reasons.contains(&reason) {
                            failed_reasons.push(reason);
                        }
                    }
                }
            }

            push_split_file_outcomes(
                entry,
                cleaned_bytes,
                cleaned_paths,
                skipped_paths,
                skipped_reasons,
                failed_paths,
                failed_reasons,
                cleaned,
                skipped,
                failed,
            );
        }
        SnapshotTargetAction::StartupBackupSingle {
            backup_dir,
            expected_files,
            ..
        } => {
            if let Err(reason) = snapshot.verify_root(&roots.codey_config_dir) {
                push_root_verify_skipped(
                    entry,
                    1,
                    vec![backup_dir.display().to_string()],
                    reason,
                    skipped,
                );
                return;
            }
            match delete_verified_startup_backup_at(
                &roots.codey_config_dir,
                backup_dir,
                expected_files,
            ) {
                Ok(StartupBackupDeleteOutcome::Cleaned {
                    freed_bytes,
                    removed_files,
                }) => {
                    cleaned.push(ExecutionItemOutcome {
                        id: entry.id.clone(),
                        category: entry.category,
                        title: entry.title.clone(),
                        freed_bytes,
                        affected_count: removed_files.max(1),
                        paths: vec![backup_dir.display().to_string()],
                        reason: None,
                    });
                }
                Ok(StartupBackupDeleteOutcome::Skipped(reason)) => {
                    skipped.push(ExecutionItemOutcome {
                        id: entry.id.clone(),
                        category: entry.category,
                        title: entry.title.clone(),
                        freed_bytes: 0,
                        affected_count: 1,
                        paths: vec![backup_dir.display().to_string()],
                        reason: Some(reason),
                    });
                }
                Err(error) => {
                    failed.push(ExecutionItemOutcome {
                        id: entry.id.clone(),
                        category: entry.category,
                        title: entry.title.clone(),
                        freed_bytes: 0,
                        affected_count: 1,
                        paths: vec![backup_dir.display().to_string()],
                        reason: Some(format!("删除启动配置备份失败：{error}")),
                    });
                }
            }
        }
        SnapshotTargetAction::Group { .. } => {}
        SnapshotTargetAction::ManagedTrees {
            root,
            targets,
            lock_file,
        } => {
            if let Err(reason) = snapshot.verify_root(root) {
                let paths = targets
                    .iter()
                    .map(|t| t.path.display().to_string())
                    .collect();
                push_root_verify_skipped(entry, targets.len(), paths, reason, skipped);
                return;
            }
            execute_tree_action(
                entry,
                root,
                targets,
                lock_file.as_deref(),
                cleaned,
                skipped,
                failed,
            );
        }
        SnapshotTargetAction::ForceTrees { targets } => run_tree_targets(
            entry,
            targets
                .iter()
                .map(|force| (&force.target, force_delete(snapshot, force))),
            cleaned,
            skipped,
            failed,
        ),
        SnapshotTargetAction::OrphanThreadHistory {
            db,
            identity,
            thread_ids,
        } => {
            let result = match snapshot.verify_root(&roots.codex_home) {
                Ok(()) => delete_orphan_history(&roots.codex_home, db, identity, thread_ids),
                Err(reason) => Err(format!("路径安全核验未通过：{reason}")),
            };
            push_database_outcome(entry, db, result, cleaned, skipped);
        }
        SnapshotTargetAction::OrphanStateThreads {
            db,
            identity,
            thread_ids,
        } => {
            let result = match snapshot.verify_root(&roots.codex_home) {
                Ok(()) => delete_orphan_state_threads(&roots.codex_home, db, identity, thread_ids),
                Err(reason) => Err(format!("路径安全核验未通过：{reason}")),
            };
            push_database_outcome(entry, db, result, cleaned, skipped);
        }
        SnapshotTargetAction::CompactDatabase { root, db, identity } => {
            let result = match snapshot.verify_root(root) {
                Ok(()) => compact_database(root, db, identity),
                Err(reason) => Err(format!("路径安全核验未通过：{reason}")),
            };
            push_database_outcome(entry, db, result, cleaned, skipped);
        }
        SnapshotTargetAction::TruncateActiveLog { kind, root, path } => {
            if let Err(reason) = snapshot.verify_root(root) {
                push_root_verify_skipped(
                    entry,
                    1,
                    vec![path.display().to_string()],
                    reason,
                    skipped,
                );
                return;
            }
            execute_truncate_active_log(roots, entry, *kind, root, path, cleaned, skipped, failed);
        }
        SnapshotTargetAction::PluginLogs {
            plugin_id,
            plugin_name,
        } => {
            let plugins_root = roots.codey_state_dir.join("codey-plugins");
            let log_dir_display = plugins_root
                .join("installed")
                .join(plugin_id)
                .join("logs")
                .display()
                .to_string();
            if let Err(reason) = snapshot.verify_root(&roots.codey_state_dir) {
                push_root_verify_skipped(entry, 1, vec![log_dir_display], reason, skipped);
                return;
            }
            match clear_logs_for_cleanup(&plugins_root, plugin_id) {
                Ok(PluginLogClearOutcome::Cleared { freed_bytes, paths }) => {
                    if paths.is_empty() && freed_bytes == 0 {
                        skipped.push(ExecutionItemOutcome {
                            id: entry.id.clone(),
                            category: entry.category,
                            title: entry.title.clone(),
                            freed_bytes: 0,
                            affected_count: 0,
                            paths: vec![log_dir_display],
                            reason: Some(format!("插件 {plugin_name} 当前已无待清空日志内容")),
                        });
                    } else {
                        let affected_count = paths.len();
                        let path_strings =
                            paths.into_iter().map(|p| p.display().to_string()).collect();
                        cleaned.push(ExecutionItemOutcome {
                            id: entry.id.clone(),
                            category: entry.category,
                            title: entry.title.clone(),
                            freed_bytes,
                            affected_count,
                            paths: cap_outcome_paths(path_strings),
                            reason: None,
                        });
                    }
                }
                Ok(PluginLogClearOutcome::Busy) => {
                    skipped.push(ExecutionItemOutcome {
                        id: entry.id.clone(),
                        category: entry.category,
                        title: entry.title.clone(),
                        freed_bytes: 0,
                        affected_count: 1,
                        paths: vec![log_dir_display],
                        reason: Some(format!(
                            "插件 {plugin_name} 正在写入日志（锁被占用），已跳过"
                        )),
                    });
                }
                Err(reason) => {
                    if reason.contains("符号链接") || reason.contains("超出") {
                        skipped.push(ExecutionItemOutcome {
                            id: entry.id.clone(),
                            category: entry.category,
                            title: entry.title.clone(),
                            freed_bytes: 0,
                            affected_count: 1,
                            paths: vec![log_dir_display],
                            reason: Some(format!("安全复核未通过：{reason}")),
                        });
                    } else {
                        failed.push(ExecutionItemOutcome {
                            id: entry.id.clone(),
                            category: entry.category,
                            title: entry.title.clone(),
                            freed_bytes: 0,
                            affected_count: 1,
                            paths: vec![log_dir_display],
                            reason: Some(reason),
                        });
                    }
                }
            }
        }
        SnapshotTargetAction::RequestLogs => {
            if let Err(reason) = snapshot.verify_root(&roots.codey_state_dir) {
                push_root_verify_skipped(
                    entry,
                    1,
                    vec![roots.codey_state_dir.display().to_string()],
                    reason,
                    skipped,
                );
                return;
            }
            let clear_res = request_log_backend.clear_all_request_logs(roots);
            let root_display = roots.codey_state_dir.display().to_string();
            let removed_paths: Vec<String> = clear_res
                .removed_files
                .iter()
                .map(|name| roots.codey_state_dir.join(name).display().to_string())
                .collect();

            if clear_res.removed_file_count > 0 {
                cleaned.push(ExecutionItemOutcome {
                    id: entry.id.clone(),
                    category: entry.category,
                    title: entry.title.clone(),
                    freed_bytes: clear_res.removed_bytes,
                    affected_count: clear_res.removed_file_count,
                    paths: cap_outcome_paths(removed_paths),
                    reason: None,
                });
            }

            if let Some(err_msg) = clear_res
                .message
                .or(clear_res.error)
                .or(clear_res.restart_error)
            {
                if clear_res.removed_file_count == 0 && err_msg.contains("未删除日志文件") {
                    skipped.push(ExecutionItemOutcome {
                        id: entry.id.clone(),
                        category: entry.category,
                        title: entry.title.clone(),
                        freed_bytes: 0,
                        affected_count: 1,
                        paths: vec![root_display],
                        reason: Some(err_msg),
                    });
                } else {
                    failed.push(ExecutionItemOutcome {
                        id: format!("{}:error", entry.id),
                        category: entry.category,
                        title: entry.title.clone(),
                        freed_bytes: 0,
                        affected_count: 1,
                        paths: vec![root_display],
                        reason: Some(err_msg),
                    });
                }
            } else if clear_res.removed_file_count == 0 {
                skipped.push(ExecutionItemOutcome {
                    id: entry.id.clone(),
                    category: entry.category,
                    title: entry.title.clone(),
                    freed_bytes: 0,
                    affected_count: 0,
                    paths: vec![root_display],
                    reason: Some("请求日志文件已不存在".to_string()),
                });
            }
        }
    }
}

fn execute_patch_cache_action(
    roots: &StorageCleanupRoots,
    entry: &SnapshotActionEntry,
    cache_dir: &Path,
    files: &[VerifiedFileTarget],
    cleaned: &mut Vec<ExecutionItemOutcome>,
    skipped: &mut Vec<ExecutionItemOutcome>,
    failed: &mut Vec<ExecutionItemOutcome>,
) {
    let outcome = with_coordinated_patch_cache_cleanup(cache_dir, |active_scan| {
        let mut cleaned_paths = Vec::new();
        let mut cleaned_bytes = 0u64;
        let mut skipped_paths = Vec::new();
        let mut skipped_reasons = Vec::new();
        let mut failed_paths = Vec::new();
        let mut failed_reasons = Vec::new();
        let mut removed_bases = Vec::new();

        for target in files {
            if active_scan == Some(target.path.as_path()) {
                skipped_paths.push(target.path.display().to_string());
                let reason = "前端资源扫描正在重新写入该缓存文件".to_string();
                if !skipped_reasons.contains(&reason) {
                    skipped_reasons.push(reason);
                }
                continue;
            }
            let meta = match ensure_managed_non_symlink_path(&roots.codey_state_dir, &target.path) {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if let Some(base) = &target.base_key {
                        removed_bases.push(base.clone());
                    }
                    skipped_paths.push(target.path.display().to_string());
                    let reason = "缓存文件已不存在".to_string();
                    if !skipped_reasons.contains(&reason) {
                        skipped_reasons.push(reason);
                    }
                    continue;
                }
                Err(error) => {
                    skipped_paths.push(target.path.display().to_string());
                    let reason = format!("路径核验未通过：{error}");
                    if !skipped_reasons.contains(&reason) {
                        skipped_reasons.push(reason);
                    }
                    continue;
                }
            };
            if !meta.is_file() || FileFingerprint::from_metadata(&meta) != target.fingerprint {
                skipped_paths.push(target.path.display().to_string());
                let reason = "扫描后缓存文件已被更新或替换".to_string();
                if !skipped_reasons.contains(&reason) {
                    skipped_reasons.push(reason);
                }
                continue;
            }
            match fs::remove_file(&target.path) {
                Ok(()) => {
                    cleaned_bytes = cleaned_bytes.saturating_add(meta.len());
                    cleaned_paths.push(target.path.display().to_string());
                    if let Some(base) = &target.base_key {
                        removed_bases.push(base.clone());
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if let Some(base) = &target.base_key {
                        removed_bases.push(base.clone());
                    }
                    skipped_paths.push(target.path.display().to_string());
                    let reason = "缓存文件已不存在".to_string();
                    if !skipped_reasons.contains(&reason) {
                        skipped_reasons.push(reason);
                    }
                }
                Err(error) => {
                    failed_paths.push(target.path.display().to_string());
                    let reason = format!("删除缓存文件失败：{error}");
                    if !failed_reasons.contains(&reason) {
                        failed_reasons.push(reason);
                    }
                }
            }
        }
        (
            (
                cleaned_bytes,
                cleaned_paths,
                skipped_paths,
                skipped_reasons,
                failed_paths,
                failed_reasons,
            ),
            removed_bases,
        )
    });

    match outcome {
        Ok((
            cleaned_bytes,
            cleaned_paths,
            skipped_paths,
            skipped_reasons,
            failed_paths,
            failed_reasons,
        )) => {
            push_split_file_outcomes(
                entry,
                cleaned_bytes,
                cleaned_paths,
                skipped_paths,
                skipped_reasons,
                failed_paths,
                failed_reasons,
                cleaned,
                skipped,
                failed,
            );
        }
        Err(reason) => {
            skipped.push(ExecutionItemOutcome {
                id: entry.id.clone(),
                category: entry.category,
                title: entry.title.clone(),
                freed_bytes: 0,
                affected_count: files.len(),
                paths: vec![cache_dir.display().to_string()],
                reason: Some(reason),
            });
        }
    }
}

fn push_database_outcome(
    entry: &SnapshotActionEntry,
    db: &Path,
    result: Result<DatabaseOutcome, String>,
    cleaned: &mut Vec<ExecutionItemOutcome>,
    skipped: &mut Vec<ExecutionItemOutcome>,
) {
    let outcome = |id: String, freed_bytes, affected_count, reason| ExecutionItemOutcome {
        id,
        category: entry.category,
        title: entry.title.clone(),
        freed_bytes,
        affected_count,
        paths: vec![db.display().to_string()],
        reason,
    };
    match result {
        Ok(result) => {
            if result.affected > 0 || result.freed_bytes > 0 {
                cleaned.push(outcome(
                    entry.id.clone(),
                    result.freed_bytes,
                    result.affected,
                    None,
                ));
            }
            if result.skipped > 0 {
                skipped.push(outcome(
                    format!("{}:skipped", entry.id),
                    0,
                    result.skipped,
                    Some(format!("{} 个会话在扫描后重新出现，已保留", result.skipped)),
                ));
            }
        }
        Err(reason) => skipped.push(outcome(format!("{}:skipped", entry.id), 0, 1, Some(reason))),
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_truncate_active_log(
    roots: &StorageCleanupRoots,
    entry: &SnapshotActionEntry,
    kind: ActiveLogKind,
    root: &Path,
    path: &Path,
    cleaned: &mut Vec<ExecutionItemOutcome>,
    skipped: &mut Vec<ExecutionItemOutcome>,
    failed: &mut Vec<ExecutionItemOutcome>,
) {
    let display = path.display().to_string();
    let outcome = |id: String, freed_bytes, affected_count, reason| ExecutionItemOutcome {
        id,
        category: entry.category,
        title: entry.title.clone(),
        freed_bytes,
        affected_count,
        paths: vec![display.clone()],
        reason,
    };
    match ensure_managed_non_symlink_path(root, path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            skipped.push(outcome(
                format!("{}:skipped", entry.id),
                0,
                1,
                Some("目标已不再是普通文件".to_string()),
            ));
            return;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            skipped.push(outcome(
                format!("{}:skipped", entry.id),
                0,
                1,
                Some("日志文件已不存在".to_string()),
            ));
            return;
        }
        Err(error) => {
            skipped.push(outcome(
                format!("{}:skipped", entry.id),
                0,
                1,
                Some(format!("路径安全核验未通过：{error}")),
            ));
            return;
        }
    }

    let result: Result<u64, String> = match kind {
        ActiveLogKind::Diagnostic => {
            codey_runtime_core::diagnostic_log::clear_diagnostic_log_at(path)
                .map_err(|error| format!("清空诊断日志失败：{error}"))
        }
        ActiveLogKind::Error => crate::error_log::clear_error_log_at(path)
            .map_err(|error| format!("清空错误日志失败：{error}")),
        ActiveLogKind::SubagentTrace => {
            let gate_root = roots.codex_home.join(crate::subagent_gate::STATE_DIRECTORY);
            crate::subagent::telemetry::clear_trace_log_at(&gate_root)
        }
    };

    match result {
        Ok(0) => skipped.push(outcome(
            format!("{}:skipped", entry.id),
            0,
            0,
            Some("日志当前已为空".to_string()),
        )),
        Ok(freed_bytes) => cleaned.push(outcome(entry.id.clone(), freed_bytes, 1, None)),
        Err(reason) => {
            if reason.contains("正在写入") || reason.contains("符号链接") || reason.contains("核验")
            {
                skipped.push(outcome(format!("{}:skipped", entry.id), 0, 1, Some(reason)));
            } else {
                failed.push(outcome(format!("{}:failed", entry.id), 0, 1, Some(reason)));
            }
        }
    }
}

fn push_reason(reasons: &mut Vec<String>, reason: String) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

/// 写入方持有的锁文件（如子代理追踪锁）在删除期间独占，避免与轮转并发。
fn lock_for_cleanup(lock_file: &Path) -> Result<Option<fs::File>, String> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_file)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("无法打开写入锁：{error}")),
    };
    crate::fs_util::acquire_exclusive_lock_with_timeout(
        &file,
        lock_file,
        std::time::Duration::from_secs(2),
        std::time::Duration::from_millis(50),
        || "文件正在写入（锁被占用），已跳过".to_string(),
        || "无法锁定写入锁".to_string(),
    )
    .map_err(|error| error.to_string())?;
    Ok(Some(file))
}

fn execute_tree_action(
    entry: &SnapshotActionEntry,
    root: &Path,
    targets: &[TreeTarget],
    lock_file: Option<&Path>,
    cleaned: &mut Vec<ExecutionItemOutcome>,
    skipped: &mut Vec<ExecutionItemOutcome>,
    failed: &mut Vec<ExecutionItemOutcome>,
) {
    let all_paths = || {
        targets
            .iter()
            .map(|t| t.path.display().to_string())
            .collect::<Vec<_>>()
    };
    let guard = if entry.category == super::CleanupCategory::CodexRuntime {
        crate::launcher::runtime_copy::lock_runtime_cache(root, std::time::Duration::ZERO)
            .map(Some)
            .map_err(|error| format!("{error:#}"))
    } else {
        lock_file
            .map(lock_for_cleanup)
            .transpose()
            .map(Option::flatten)
    };
    let _guard = match guard {
        Ok(guard) => guard,
        Err(reason) => {
            skipped.push(ExecutionItemOutcome {
                id: format!("{}:skipped", entry.id),
                category: entry.category,
                title: entry.title.clone(),
                freed_bytes: 0,
                affected_count: targets.len(),
                paths: cap_outcome_paths(all_paths()),
                reason: Some(reason),
            });
            return;
        }
    };

    let protected = if entry.category == super::CleanupCategory::DeletedSessionData {
        match super::extra_scopes::referenced_session_files(root, targets) {
            Ok(paths) => paths,
            Err(reason) => {
                push_root_verify_skipped(entry, targets.len(), all_paths(), reason, skipped);
                return;
            }
        }
    } else {
        HashSet::new()
    };
    let active_runtime_keys = if entry.category == super::CleanupCategory::CodexRuntime {
        match crate::launcher::runtime_copy::active_runtime_copy_keys() {
            Ok(keys) => Some(keys),
            Err(reason) => {
                push_root_verify_skipped(entry, targets.len(), all_paths(), reason, skipped);
                return;
            }
        }
    } else {
        None
    };
    run_tree_targets(
        entry,
        targets.iter().map(|target| {
            let result = if protected.contains(target.path.as_path()) {
                Err("扫描后会话或附件已重新被引用，已保留".to_string())
            } else if active_runtime_keys.as_ref().is_some_and(|keys| {
                keys.contains(&crate::fs_util::windows_path_comparison_key(&target.path))
            }) {
                Err("扫描后运行副本已重新被占用，已保留".to_string())
            } else if active_runtime_keys.is_some() {
                delete_runtime_copy(root, target)
            } else {
                delete_tree(root, target)
            };
            (target, result)
        }),
        cleaned,
        skipped,
        failed,
    );
}

// 运行副本必须整体核对。隔离前后各检查一次，避免先删掉未变化的文件才发现有新增或替换。
fn verify_runtime_copy(
    root: &Path,
    path: &Path,
    target: &TreeTarget,
) -> Result<TreeTarget, String> {
    use super::tree::{TreeScanError, collect_tree};

    let current = collect_tree(root, path, &super::CancelFlag::new(), false)
        .map_err(|error| match error {
            TreeScanError::Missing => "运行副本已不存在".to_string(),
            TreeScanError::Rejected(reason) => reason,
            TreeScanError::Cancelled => "运行副本核验已取消".to_string(),
        })?
        .target;
    if !current.is_dir
        || !target.is_dir
        || !current.dirs.is_empty()
        || !target.dirs.is_empty()
        || current.files.len() != target.files.len()
        || !current.files.iter().all(|(file, fp)| {
            target
                .files
                .iter()
                .any(|(old, expected)| old.file_name() == file.file_name() && expected == fp)
        })
    {
        return Err("扫描后运行副本内容已变化，已整体保留".to_string());
    }
    Ok(current)
}

fn delete_runtime_copy(root: &Path, target: &TreeTarget) -> Result<TreeDeleteOutcome, String> {
    if target.path.parent() != Some(root)
        || !crate::launcher::runtime_copy::is_complete_runtime_copy(&target.path)
    {
        return Err("运行副本已变化或路径核验未通过，已保留".to_string());
    }
    verify_runtime_copy(root, &target.path, target)?;
    // 手动清理使用独立名称。若还原失败，启动器也不能把剩余文件当作自动清理的垃圾。
    let isolated = root.join(format!(".cleanup-{}", crate::uuid::Uuid::new_v4().simple()));
    fs::rename(&target.path, &isolated)
        .map_err(|error| format!("运行副本正被占用或无法隔离，已保留：{error}"))?;
    delete_isolated_runtime(root, target, &isolated)
}

pub(super) fn delete_isolated_runtime(
    root: &Path,
    target: &TreeTarget,
    isolated: &Path,
) -> Result<TreeDeleteOutcome, String> {
    let mut result =
        verify_runtime_copy(root, isolated, target).and_then(|current| delete_tree(root, &current));
    if matches!(fs::symlink_metadata(isolated), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
    {
        return result;
    }
    // 即使部分文件已删除，也必须还原余下内容。目录只剩下复核期间新增的文件时同样报告保留。
    let restore = match fs::symlink_metadata(&target.path) {
        Ok(_) => Err(std::io::ErrorKind::AlreadyExists.into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::rename(isolated, &target.path)
        }
        Err(error) => Err(error),
    };
    if let Err(error) = restore {
        let mut outcome = result.unwrap_or_else(|reason| TreeDeleteOutcome {
            failure: Some(reason),
            ..TreeDeleteOutcome::default()
        });
        outcome.failed_files += 1;
        let restore_error = format!(
            "无法还原运行副本，剩余文件已保留在 {}：{error}",
            isolated.display()
        );
        outcome.failure = Some(match outcome.failure {
            Some(reason) => format!("{reason}；{restore_error}"),
            None => restore_error,
        });
        return Ok(outcome);
    }
    if let Ok(out) = &mut result
        && out.kept_files == 0
        && out.failed_files == 0
        && out.busy_files == 0
    {
        out.kept_files = 1;
    }
    result
}

/// 强制删除前按目标重新检查保护条件；条件不再满足（例如更新开始安装、备份被恢复流程引用）时跳过。
fn force_delete(snapshot: &ScanSnapshot, force: &ForceTarget) -> Result<TreeDeleteOutcome, String> {
    let roots = &snapshot.roots;
    snapshot
        .verify_root(&force.root)
        .map_err(|reason| format!("路径安全核验未通过：{reason}"))?;
    let delete = || delete_tree(&force.root, &force.target);
    match &force.guard {
        ForceGuard::None => delete(),
        ForceGuard::UpdatesIdle => match update_activity_blocks(roots, &force.target.path) {
            Some(reason) => Err(reason),
            None => delete(),
        },
        ForceGuard::StartupBackupUnreferenced => {
            with_startup_backup_unreferenced(&roots.codey_config_dir, &force.target.path, delete)?
        }
        ForceGuard::SessionUnregistered(ids) => {
            let mut registered = registered_database_ids(&roots.codex_home)?;
            registered.extend(session_index_ids(&roots.codex_home)?);
            if ids.iter().any(|id| registered.contains(id)) {
                return Err("该会话已重新登记到 Codex，已保留".to_string());
            }
            delete()
        }
    }
}

fn run_tree_targets<'a>(
    entry: &SnapshotActionEntry,
    results: impl Iterator<Item = (&'a TreeTarget, Result<TreeDeleteOutcome, String>)>,
    cleaned: &mut Vec<ExecutionItemOutcome>,
    skipped: &mut Vec<ExecutionItemOutcome>,
    failed: &mut Vec<ExecutionItemOutcome>,
) {
    let mut cleaned_bytes = 0u64;
    let mut cleaned_paths = Vec::new();
    let mut skipped_paths = Vec::new();
    let mut skipped_reasons = Vec::new();
    let mut failed_paths = Vec::new();
    let mut failed_reasons = Vec::new();
    for (target, result) in results {
        let display = target.path.display().to_string();
        match result {
            Ok(outcome) if outcome.missing => {
                skipped_paths.push(display);
                push_reason(&mut skipped_reasons, "扫描后已被移除".to_string());
            }
            Ok(outcome) => {
                cleaned_bytes = cleaned_bytes.saturating_add(outcome.freed_bytes);
                if outcome.kept_files > 0 || outcome.busy_files > 0 {
                    skipped_paths.push(display.clone());
                }
                if outcome.kept_files > 0 {
                    push_reason(
                        &mut skipped_reasons,
                        "扫描后有文件发生变化或新增，这部分已保留".to_string(),
                    );
                }
                if outcome.busy_files > 0 {
                    push_reason(
                        &mut skipped_reasons,
                        "部分文件正被运行中的进程占用，已自动保留".to_string(),
                    );
                }
                if outcome.failed_files > 0 {
                    failed_paths.push(display.clone());
                    push_reason(
                        &mut failed_reasons,
                        outcome
                            .failure
                            .unwrap_or_else(|| "部分文件删除失败".to_string()),
                    );
                }
                if outcome.removed_files > 0
                    || (outcome.kept_files == 0
                        && outcome.busy_files == 0
                        && outcome.failed_files == 0)
                {
                    cleaned_paths.push(display);
                }
            }
            Err(reason) => {
                skipped_paths.push(display);
                push_reason(&mut skipped_reasons, reason);
            }
        }
    }
    push_split_file_outcomes(
        entry,
        cleaned_bytes,
        cleaned_paths,
        skipped_paths,
        skipped_reasons,
        failed_paths,
        failed_reasons,
        cleaned,
        skipped,
        failed,
    );
}

#[allow(clippy::too_many_arguments)]
fn push_split_file_outcomes(
    entry: &SnapshotActionEntry,
    cleaned_bytes: u64,
    cleaned_paths: Vec<String>,
    skipped_paths: Vec<String>,
    skipped_reasons: Vec<String>,
    failed_paths: Vec<String>,
    failed_reasons: Vec<String>,
    cleaned: &mut Vec<ExecutionItemOutcome>,
    skipped: &mut Vec<ExecutionItemOutcome>,
    failed: &mut Vec<ExecutionItemOutcome>,
) {
    if !cleaned_paths.is_empty() {
        let count = cleaned_paths.len();
        cleaned.push(ExecutionItemOutcome {
            id: entry.id.clone(),
            category: entry.category,
            title: entry.title.clone(),
            freed_bytes: cleaned_bytes,
            affected_count: count,
            paths: cap_outcome_paths(cleaned_paths),
            reason: None,
        });
    }
    if !skipped_paths.is_empty() {
        let count = skipped_paths.len();
        skipped.push(ExecutionItemOutcome {
            id: format!("{}:skipped", entry.id),
            category: entry.category,
            title: entry.title.clone(),
            freed_bytes: 0,
            affected_count: count,
            paths: cap_outcome_paths(skipped_paths),
            reason: Some(skipped_reasons.join("；")),
        });
    }
    if !failed_paths.is_empty() {
        let count = failed_paths.len();
        failed.push(ExecutionItemOutcome {
            id: format!("{}:failed", entry.id),
            category: entry.category,
            title: entry.title.clone(),
            freed_bytes: 0,
            affected_count: count,
            paths: cap_outcome_paths(failed_paths),
            reason: Some(failed_reasons.join("；")),
        });
    }
}

pub(crate) fn reveal_verified_storage_path(
    snapshot: &ScanSnapshot,
    raw_path: &str,
) -> Result<(), String> {
    let target = PathBuf::from(raw_path.trim());
    if !target.is_absolute() {
        return Err("查看位置要求提供受管理目录内的绝对路径".to_string());
    }
    let Some(managed_root) = snapshot.revealable_paths.get(&target) else {
        return Err("只能打开当前扫描结果中出现的受管路径".to_string());
    };
    snapshot
        .verify_root(managed_root)
        .map_err(|error| format!("路径安全核验失败：{error}"))?;
    let meta = ensure_managed_non_symlink_path(managed_root, &target)
        .map_err(|error| format!("路径安全核验失败：{error}"))?;

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if meta.is_file() {
            cmd.arg("-R").arg(&target);
        } else if meta.is_dir() {
            cmd.arg(&target);
        } else {
            return Err("目标不是普通文件或目录".to_string());
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|error| format!("无法在访达中显示位置：{error}"))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let clean_target = normalize_windows_explorer_path(&target);
        let clean_text = clean_target.to_string_lossy();
        if clean_text.contains('"') {
            return Err("目标路径包含非法引号字符".to_string());
        }
        let mut cmd = Command::new("explorer.exe");
        if meta.is_file() {
            cmd.raw_arg(format!("/select,\"{clean_text}\""));
        } else if meta.is_dir() {
            cmd.arg(&clean_target);
        } else {
            return Err("目标不是普通文件或目录".to_string());
        }
        cmd.spawn()
            .map(|_| ())
            .map_err(|error| format!("无法在资源管理器中显示位置：{error}"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = if meta.is_dir() {
            target.as_path()
        } else {
            target
                .parent()
                .ok_or_else(|| "文件路径无父目录".to_string())?
        };
        Command::new("xdg-open")
            .arg(dir)
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("无法使用系统文件管理器打开位置：{error}"))
    }
}

#[cfg(any(windows, all(test, feature = "unit-tests")))]
pub(super) fn normalize_windows_explorer_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    let stripped = if let Some(rest) = text.strip_prefix(r"\\?\") {
        if let Some(unc) = rest.strip_prefix(r"UNC\") {
            format!(r"\\{unc}")
        } else {
            rest.to_string()
        }
    } else {
        text.into_owned()
    };
    PathBuf::from(stripped.replace('/', r"\"))
}
