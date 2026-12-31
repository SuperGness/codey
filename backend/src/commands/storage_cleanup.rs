use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::uuid::Uuid;
use serde_json::{Value, json};

use super::{AppShutdownReason, AppState, argument, optional_argument, string_argument};
use crate::codex_config::codex_home;
use crate::route_request_log::RouteRequestLogClearResult;
use crate::storage_cleanup::{
    CancelFlag, CleanupCategory, RequestLogClearBackend, ScanProgress, StorageCleanupRoots,
    default_codex_app_dirs, execute_storage_cleanup_with_options, reveal_verified_storage_path,
    scan_storage_cleanup_with_progress,
};

pub(super) struct ActiveStorageScan {
    pub scan_id: String,
    pub cancel: CancelFlag,
    pub progress: Arc<ScanProgress>,
}

struct PrecomputedRequestLogBackend {
    result: Option<RouteRequestLogClearResult>,
}

impl RequestLogClearBackend for PrecomputedRequestLogBackend {
    fn clear_all_request_logs(&self, _roots: &StorageCleanupRoots) -> RouteRequestLogClearResult {
        self.result.clone().unwrap_or_else(|| {
            RouteRequestLogClearResult::failed(false, "未预备请求日志清理上下文")
        })
    }
}

pub(super) async fn invoke(
    state: &Arc<AppState>,
    command: &str,
    args: &Value,
) -> Result<Value, String> {
    match command {
        "scan_storage_cleanup" => start_scan(state, args).await,
        "cancel_storage_cleanup_scan" => cancel_scan(state, args).await,
        "get_storage_cleanup_scan_progress" => scan_progress(state, args).await,
        "execute_storage_cleanup" => execute_cleanup(state, args).await,
        "reveal_storage_cleanup_path" => reveal_path(state, args).await,
        _ => Err(format!("未知存储清理命令：{command}")),
    }
}

async fn build_roots_from_state(state: &AppState) -> Result<StorageCleanupRoots, String> {
    let codey_config_dir = state
        .store
        .path()
        .parent()
        .ok_or_else(|| "Codey 配置路径缺少父目录".to_string())?
        .to_path_buf();
    let available_update_version = state
        .available_update
        .read()
        .await
        .as_ref()
        .filter(|check| check.update_available)
        .map(|check| check.latest_version.clone());
    let shutting_down_for_update = state.shutting_down.load(Ordering::Acquire)
        || matches!(
            *state.shutdown_reason.borrow(),
            Some(AppShutdownReason::InstallUpdate)
        );
    let codex_home_dir = codex_home().to_path_buf();
    let codey_state_dir = codey_runtime_core::paths::default_app_state_dir();
    let app_dirs = default_codex_app_dirs();
    let distinct_real_dir = |candidate: std::path::PathBuf| -> Option<std::path::PathBuf> {
        let meta = std::fs::metadata(&candidate).ok()?;
        if !meta.is_dir() {
            return None;
        }
        let overlaps = [&codex_home_dir, &codey_config_dir, &codey_state_dir]
            .into_iter()
            .any(|existing| crate::fs_util::managed_paths_overlap(&candidate, existing));
        (!overlaps).then_some(candidate)
    };
    let legacy_codey_dir = crate::directories::BaseDirs::new()
        .and_then(|base| distinct_real_dir(base.home_dir().join(".codey")));
    let codey_runtime_dir = cfg!(windows)
        .then(|| {
            crate::launcher::runtime_copy::windows_cli_runtime_cache_root()
                .and_then(distinct_real_dir)
        })
        .flatten();
    Ok(StorageCleanupRoots {
        codex_home: codex_home_dir,
        codey_config_dir,
        codey_state_dir,
        codey_runtime_dir,
        codex_app_data_dir: app_dirs.data_dir,
        codex_app_cache_dir: app_dirs.cache_dir,
        codex_bundle_cache_dir: app_dirs.bundle_cache_dir,
        codex_app_logs_dir: app_dirs.logs_dir,
        legacy_codey_dir,
        current_version: env!("CARGO_PKG_VERSION").to_string(),
        available_update_version,
        shutting_down_for_update,
    })
}

async fn start_scan(state: &Arc<AppState>, args: &Value) -> Result<Value, String> {
    let requested_id = optional_argument::<String>(args, "scanId")?
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let scan_id = requested_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    let cancel = CancelFlag::new();
    let progress = Arc::new(ScanProgress::default());

    {
        let mut active = state.storage_cleanup_scan.lock().await;
        if let Some(previous) = active.replace(ActiveStorageScan {
            scan_id: scan_id.clone(),
            cancel: cancel.clone(),
            progress: progress.clone(),
        }) {
            previous.cancel.cancel();
        }
    }

    let roots = build_roots_from_state(state).await?;
    let worker_id = scan_id.clone();
    let worker_cancel = cancel.clone();
    let scan_outcome = tokio::task::spawn_blocking(move || {
        scan_storage_cleanup_with_progress(worker_id, roots, &worker_cancel, &progress)
    })
    .await
    .map_err(|error| format!("存储清理扫描任务异常退出：{error}"))?;

    {
        let mut active = state.storage_cleanup_scan.lock().await;
        if active
            .as_ref()
            .is_some_and(|current| current.scan_id == scan_id)
        {
            *active = None;
        }
    }

    let Some((report, snapshot)) = scan_outcome else {
        return Ok(json!({
            "status": "cancelled",
            "scanId": scan_id,
        }));
    };
    if cancel.is_cancelled() {
        return Ok(json!({
            "status": "cancelled",
            "scanId": scan_id,
        }));
    }

    *state.storage_cleanup_snapshot.lock().await = Some(snapshot);
    serde_json::to_value(report).map_err(|error| format!("序列化扫描结果失败：{error}"))
}

async fn cancel_scan(state: &Arc<AppState>, args: &Value) -> Result<Value, String> {
    let target_id = optional_argument::<String>(args, "scanId")?
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let mut active = state.storage_cleanup_scan.lock().await;
    if let Some(current) = active.as_ref()
        && target_id
            .as_deref()
            .is_none_or(|expected| expected == current.scan_id)
    {
        current.cancel.cancel();
        *active = None;
    }
    Ok(json!({ "status": "ok" }))
}

async fn scan_progress(state: &Arc<AppState>, args: &Value) -> Result<Value, String> {
    let scan_id = string_argument(args, "scanId")?;
    let active = state.storage_cleanup_scan.lock().await;
    let Some(current) = active.as_ref().filter(|current| current.scan_id == scan_id) else {
        return Ok(json!({ "status": "idle", "scanId": scan_id }));
    };
    let snapshot = current.progress.snapshot();
    Ok(json!({
        "status": "running",
        "scanId": scan_id,
        "total": snapshot.total,
        "completed": snapshot.completed,
        "running": snapshot.running,
    }))
}

async fn execute_cleanup(state: &Arc<AppState>, args: &Value) -> Result<Value, String> {
    let confirmed = argument::<bool>(args, "confirmed")?;
    if !confirmed {
        return Err("永久删除操作必须经过明确确认".to_string());
    }
    let scan_id = string_argument(args, "scanId")?;
    let selected_item_ids = argument::<Vec<String>>(args, "selectedItemIds")?;
    let confirmed_protected =
        optional_argument::<bool>(args, "confirmedProtected")?.unwrap_or(false);
    if selected_item_ids.is_empty() {
        return Err("未选择任何要清理的项目".to_string());
    }

    let fresh_roots = build_roots_from_state(state).await?;
    let mut snapshot = {
        let mut slot = state.storage_cleanup_snapshot.lock().await;
        match slot.as_ref() {
            Some(current) if current.scan_id == scan_id => slot.take().unwrap(),
            _ => {
                return Err("当前扫描结果已过期或已执行过清理，请重新扫描后再确认".to_string());
            }
        }
    };

    // 更新状态以执行时为准，避免扫描后才开始的安装被忽略。
    snapshot.roots.shutting_down_for_update = fresh_roots.shutting_down_for_update;
    snapshot.roots.available_update_version = fresh_roots.available_update_version;

    // 日志清理会自行取得运行锁，先完成这一步，再为运行副本加锁。
    let wants_request_logs = selected_item_ids.iter().any(|id| id == "request-logs")
        && snapshot.actions.contains_key("request-logs");
    let precomputed_request_logs = if wants_request_logs {
        match snapshot.verify_root(&snapshot.roots.codey_state_dir) {
            Ok(()) => Some(
                super::clear_route_request_logs_raw(state, snapshot.roots.codey_state_dir.clone())
                    .await,
            ),
            Err(reason) => Some(RouteRequestLogClearResult::failed(
                false,
                format!("路径安全核验未通过：{reason}"),
            )),
        }
    } else {
        None
    };

    // 清理运行副本时阻塞并发启动/重启，避免刚核验为空闲的目录在删除期间被 Codex 启用。
    let wants_codex_runtime = selected_item_ids.iter().any(|id| {
        snapshot
            .actions
            .get(id)
            .is_some_and(|entry| entry.category == CleanupCategory::CodexRuntime)
    });
    let _runtime_operation = if wants_codex_runtime {
        Some(state.runtime_operation.lock().await)
    } else {
        None
    };

    let backend = PrecomputedRequestLogBackend {
        result: precomputed_request_logs,
    };
    let report = tokio::task::spawn_blocking(move || {
        execute_storage_cleanup_with_options(
            snapshot,
            &selected_item_ids,
            &backend,
            confirmed_protected,
        )
    })
    .await
    .map_err(|error| format!("存储清理执行任务异常退出：{error}"))?;

    serde_json::to_value(report).map_err(|error| format!("序列化清理结果失败：{error}"))
}

async fn reveal_path(state: &Arc<AppState>, args: &Value) -> Result<Value, String> {
    let scan_id = string_argument(args, "scanId")?;
    let path = string_argument(args, "path")?;
    let snapshot = {
        let slot = state.storage_cleanup_snapshot.lock().await;
        match slot.as_ref() {
            Some(current) if current.scan_id == scan_id => current.clone(),
            _ => return Err("当前扫描快照已失效，请重新扫描后查看位置".to_string()),
        }
    };
    tokio::task::spawn_blocking(move || reveal_verified_storage_path(&snapshot, &path))
        .await
        .map_err(|error| format!("打开目录位置任务异常退出：{error}"))??;
    Ok(json!({ "status": "ok" }))
}

#[cfg(all(test, feature = "unit-tests"))]
#[tokio::test]
async fn combined_runtime_and_request_log_cleanup_releases_the_runtime_lock() {
    use crate::storage_cleanup::{scan_storage_cleanup, write_runtime_copy};
    use std::{fs, time::Duration};

    let temp = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::with_store(crate::config::ConfigStore::new(
        temp.path().join("config.json"),
    )));
    let runtime = temp.path().join("runtime");
    let roots = StorageCleanupRoots {
        codex_home: temp.path().join("home"),
        codey_config_dir: temp.path().join("config"),
        codey_state_dir: temp.path().join("state"),
        codey_runtime_dir: Some(runtime.clone()),
        codex_app_data_dir: None,
        codex_app_cache_dir: None,
        codex_bundle_cache_dir: None,
        codex_app_logs_dir: None,
        legacy_codey_dir: None,
        current_version: env!("CARGO_PKG_VERSION").into(),
        available_update_version: None,
        shutting_down_for_update: false,
    };
    for root in roots.managed_roots() {
        fs::create_dir_all(root).unwrap();
    }
    let log = roots.codey_state_dir.join("route-requests.ndjson");
    fs::write(&log, b"{}\n").unwrap();
    let old = write_runtime_copy(&runtime, "1111111111111111", Duration::from_secs(3 * 86400));
    let recent = write_runtime_copy(&runtime, "2222222222222222", Duration::from_secs(1));
    let (_, snapshot) = scan_storage_cleanup("both".into(), roots, &CancelFlag::new()).unwrap();
    *state.storage_cleanup_snapshot.lock().await = Some(snapshot);
    let args = json!({
        "confirmed": true, "scanId": "both",
        "selectedItemIds": ["codex-runtime", "request-logs"],
    });
    let report = tokio::time::timeout(Duration::from_secs(5), execute_cleanup(&state, &args))
        .await
        .expect("组合清理重复等待运行锁")
        .unwrap();
    assert_eq!(report["failed"], json!([]));
    assert!(
        !log.exists() && !old.exists() && recent.exists(),
        "{report}"
    );
    assert!(state.runtime_operation.try_lock().is_ok());
}
