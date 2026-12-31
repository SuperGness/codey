use std::path::PathBuf;
use std::sync::{Arc, OnceLock, atomic::Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use serde_json::{Value, json};
use tokio::sync::oneshot;

#[cfg(windows)]
use super::ensure_windows_codex_app_path;
use super::webhooks::{
    RecentSessionScanTask, await_recent_session_scan, start_recent_session_scan,
    start_waiting_webhook_watcher, stop_waiting_webhook_watcher, webhook_watcher_should_run,
};
use super::{
    AppState, RestartInProgressGuard, ScheduledRestart, current_update_platform,
    make_bridge_handler, prepare_routes_for_current_launch, runtime_requires_restart,
    sync_provider_models_for_launch,
};
use crate::codex_config::codex_home;
use crate::error_log;
use crate::launcher::{
    CodexExit, CodeyRuntime, prepare_persistent_router_resume_shim, restore_previous_runtime_state,
};

const CODEX_APP_VERSION_CACHE_TTL: Duration = Duration::from_secs(30);

fn remote_compaction_status_value(
    config: &crate::config::CodeyConfig,
    applied: Option<&crate::config::CodeyConfig>,
) -> Value {
    let configured = config.local_router_enabled && config.runtime_supports_remote_compaction();
    let active = applied
        .filter(|applied| applied.local_router_enabled)
        .map(|applied| applied.runtime_supports_remote_compaction());
    json!({
        "configured": configured,
        "active": active,
        "configuredMode": if config.local_router_enabled { config.remote_compaction_mode() } else { "local" },
        "activeMode": applied.filter(|applied| applied.local_router_enabled).map(|applied| applied.remote_compaction_mode()),
        "restartRequired": applied.is_some_and(|applied| {
            applied.local_router_enabled != config.local_router_enabled
                || super::models::remote_compaction_transport_requires_restart(applied, config)
        }),
        "blockingRoutes": config.remote_compaction_blockers(),
    })
}

#[cfg(any(windows, test))]
mod crash_recovery;
#[cfg(any(windows, test))]
pub(super) use crash_recovery::CrashRecoveryBudget;

pub(super) struct CodexAppVersionCache {
    runtime_app_path: Option<PathBuf>,
    configured_app_path: String,
    version: String,
    checked_at: Option<Instant>,
    generation: u64,
    refreshing: bool,
}

fn runtime_feature_status_value(
    olem_active: bool,
    olem_startup_error: Option<&str>,
    subagent_optimization_active: bool,
    active_notification_channel_count: usize,
) -> Value {
    json!({
        "olemActive": olem_active,
        "olemStartupError": olem_startup_error,
        "subagentOptimizationActive": subagent_optimization_active,
        "notificationChannelsActive": active_notification_channel_count > 0,
        "activeNotificationChannelCount": active_notification_channel_count,
    })
}

fn codey_launch_id() -> &'static str {
    static LAUNCH_ID: OnceLock<String> = OnceLock::new();
    LAUNCH_ID.get_or_init(|| {
        let started_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        format!("{}-{started_ms}", std::process::id())
    })
}

pub async fn runtime_status(state: &Arc<AppState>) -> Result<Value, String> {
    runtime_status_with_options(state, false).await
}

pub(super) async fn runtime_status_with_options(
    state: &Arc<AppState>,
    refresh_injection_status: bool,
) -> Result<Value, String> {
    let runtime = state.runtime.lock().await.clone();
    // 先读取运行时状态，避免持配置读锁跨 await 阻塞后续配置写入。
    let subagent_restart_config = match runtime.as_ref() {
        Some(runtime) => runtime.subagent_restart_config().await,
        None => None,
    };
    let config = state.config.read().await;
    let profile = config.active_profile();
    let active_profile_id = profile
        .as_ref()
        .map(|profile| profile.id.clone())
        .unwrap_or_default();
    let active_profile_name = profile
        .as_ref()
        .map(|profile| profile.name.clone())
        .unwrap_or_default();
    let configured_codex_app_path = config.codex_app_path.clone();
    let codey_update_policy = config.codey_update_policy;
    let official_account_available = config.official_account_available_this_launch;
    let official_account_status = config.official_account_status_this_launch;
    let runtime_codex_app_path = runtime
        .as_ref()
        .map(|runtime| runtime.codex_app_path.clone());
    let apply_status = super::config_apply::status(state);
    let restart_required = runtime.as_ref().is_some_and(|runtime| {
        state.olem.requires_restart(config.managed_olem_enabled())
            || runtime_requires_restart(runtime, subagent_restart_config.as_ref(), &config)
    });
    let olem_active = runtime.as_ref().is_some_and(|runtime| runtime.olem_active);
    let subagent_optimization_active = runtime
        .as_ref()
        .is_some_and(|runtime| runtime.applied_config.subagent_optimization);
    let configured_notification_channel_count = config.webhook.enabled_channel_count();
    let remote_compaction = remote_compaction_status_value(
        &config,
        runtime.as_ref().map(|runtime| &runtime.applied_config),
    );
    drop(config);
    let notification_watcher_active = runtime.is_some()
        && state
            .waiting_watcher_task
            .lock()
            .await
            .as_ref()
            .is_some_and(|task| !task.is_finished());
    let active_notification_channel_count = if notification_watcher_active {
        configured_notification_channel_count
    } else {
        0
    };
    let mut status = json!({
        "configApply": apply_status,
        "running": runtime.is_some(),
        "appVersion": env!("CARGO_PKG_VERSION"),
        "codeyLaunchId": codey_launch_id(),
        "codeyUpdatePolicy": codey_update_policy,
        "clientPlatform": current_update_platform(),
        "activeProfileId": active_profile_id,
        "activeProfileName": active_profile_name,
        "officialAccountAvailable": official_account_available,
        "officialAccountStatus": official_account_status,
        "restartRequired": restart_required,
        "olemLocalActive": runtime.as_ref().filter(|r| r.olem_active).and_then(|r| r.applied_config.olem_local.as_ref()),
        "remoteCompaction": remote_compaction,
        "restartInProgress": state.restart_in_progress.load(Ordering::Acquire),
    });
    if let (Some(status), Some(feature_status)) = (
        status.as_object_mut(),
        runtime_feature_status_value(
            olem_active,
            runtime
                .as_ref()
                .and_then(|r| r.olem_startup_error.as_deref()),
            subagent_optimization_active,
            active_notification_channel_count,
        )
        .as_object(),
    ) {
        status.extend(feature_status.clone());
    }
    let (codex_app_version, startup_error, available_update) = tokio::join!(
        codex_app_version_for_status(state, runtime_codex_app_path, configured_codex_app_path),
        async { state.startup_error.read().await.clone() },
        async { state.available_update.read().await.clone() },
    );
    if let Some(object) = status.as_object_mut() {
        object.insert("codexAppVersion".into(), Value::String(codex_app_version));
        if let Some(error) = startup_error {
            object.insert("startupError".into(), Value::String(error));
        }
        if let Some(update) = available_update
            && codey_update_policy != crate::config::CodeyUpdatePolicy::Off
            && (codey_update_policy == crate::config::CodeyUpdatePolicy::Experimental
                || !update.latest_version.contains('-'))
        {
            object.insert(
                "availableUpdate".into(),
                serde_json::to_value(update).expect("update metadata must be JSON-serializable"),
            );
        }
    }
    if let Some(runtime) = runtime.as_ref()
        && let Some(object) = status.as_object_mut()
    {
        object.insert(
            "codexAppPath".into(),
            Value::String(runtime.codex_app_path.to_string_lossy().to_string()),
        );
        object.insert(
            "maintenance".into(),
            serde_json::to_value(&runtime.maintenance)
                .expect("maintenance status must be JSON-serializable"),
        );
        let injection_statuses = if refresh_injection_status {
            runtime.refresh_injection_statuses().await
        } else {
            runtime.injection_statuses.read().await.clone()
        };
        object.insert(
            "injectionScripts".into(),
            serde_json::to_value(injection_statuses.as_ref())
                .expect("injection statuses must be JSON-serializable"),
        );
    }
    Ok(status)
}

async fn codex_app_version_for_status(
    state: &Arc<AppState>,
    runtime_app_path: Option<PathBuf>,
    configured_app_path: String,
) -> String {
    cached_codex_app_version(
        state,
        runtime_app_path,
        configured_app_path,
        Arc::new(|runtime_path: Option<PathBuf>, configured_path: String| {
            error_log::refresh_codex_app_version(runtime_path.as_deref(), Some(&configured_path))
                .unwrap_or_default()
        }),
    )
    .await
}

type VersionLookup = dyn Fn(Option<PathBuf>, String) -> String + Send + Sync;

async fn cached_codex_app_version(
    state: &Arc<AppState>,
    runtime_app_path: Option<PathBuf>,
    configured_app_path: String,
    lookup: Arc<VersionLookup>,
) -> String {
    let mut cache = state.codex_app_version_cache.lock().await;
    let cached = cache.get_or_insert_with(|| CodexAppVersionCache {
        runtime_app_path: runtime_app_path.clone(),
        configured_app_path: configured_app_path.clone(),
        version: String::new(),
        checked_at: None,
        generation: 0,
        refreshing: false,
    });
    if cached.runtime_app_path != runtime_app_path
        || cached.configured_app_path != configured_app_path
    {
        cached.runtime_app_path = runtime_app_path;
        cached.configured_app_path = configured_app_path;
        cached.version.clear();
        cached.checked_at = None;
        cached.generation = cached.generation.wrapping_add(1);
    }
    if !cached.refreshing
        && cached
            .checked_at
            .is_none_or(|checked| checked.elapsed() >= CODEX_APP_VERSION_CACHE_TTL)
        && !state.is_shutting_down()
    {
        cached.refreshing = true;
        tokio::spawn(refresh_codex_app_version_cache(Arc::clone(state), lookup));
    }
    cached.version.clone()
}

async fn refresh_codex_app_version_cache(state: Arc<AppState>, lookup: Arc<VersionLookup>) {
    // 一个后台任务串行探测；路径连续变化时只保留最新请求，避免慢卷扫描堆积。
    loop {
        let (runtime_path, configured_path, generation) = {
            let mut cache = state.codex_app_version_cache.lock().await;
            let Some(cached) = cache.as_mut() else { return };
            if state.is_shutting_down() {
                cached.refreshing = false;
                return;
            }
            (
                cached.runtime_app_path.clone(),
                cached.configured_app_path.clone(),
                cached.generation,
            )
        };
        let lookup = Arc::clone(&lookup);
        let shutdown_state = Arc::clone(&state);
        let version = tokio::task::spawn_blocking(move || {
            if shutdown_state.is_shutting_down() {
                return String::new();
            }
            lookup(runtime_path, configured_path)
        })
        .await
        .unwrap_or_default();
        let mut cache = state.codex_app_version_cache.lock().await;
        let Some(cached) = cache.as_mut() else { return };
        if cached.generation == generation {
            cached.version = version;
            // 未找到版本或任务失败也缓存，避免状态轮询反复扫描磁盘。
            cached.checked_at = Some(Instant::now());
            cached.refreshing = false;
            return;
        }
    }
}

fn ensure_runtime_can_start(state: &AppState) -> Result<(), String> {
    if state.is_shutting_down() {
        return Err("Codey 正在退出，无法启动 Codex".to_string());
    }
    // 平台限制原来要等 Codex 被停掉、本地路由起来之后才发现。这里直接拒绝，
    // 避免为一次必然失败的启动改写用户的 config.toml。
    if !crate::codex_config::runtime_router_platform_supported() {
        return Err(crate::codex_config::unsupported_runtime_platform_message().to_string());
    }
    Ok(())
}

async fn reclaim_initial_session_scan(
    state: &Arc<AppState>,
    initial_scan_task: Option<RecentSessionScanTask>,
) {
    if let Some(initial_scan_task) = initial_scan_task {
        let (initial_event_cache, _) = await_recent_session_scan(initial_scan_task).await;
        *state.recent_session_event_cache.lock().await = Some(initial_event_cache);
    }
}

async fn forward_codex_exit_to_codey_shutdown(
    exit_state: Arc<AppState>,
    codex_exit: oneshot::Receiver<CodexExit>,
    runtime_generation: u64,
) {
    forward_codex_exit_with_operations(
        exit_state,
        codex_exit,
        runtime_generation,
        #[cfg(windows)]
        Some(&crash_recovery::SystemRecovery),
        #[cfg(all(test, not(windows)))]
        None::<&crash_recovery::SystemRecovery>,
    )
    .await;
}

async fn forward_codex_exit_with_operations(
    exit_state: Arc<AppState>,
    codex_exit: oneshot::Receiver<CodexExit>,
    runtime_generation: u64,
    #[cfg(any(windows, test))] recovery: Option<&impl crash_recovery::RecoveryOperations>,
) {
    let Ok(exit) = codex_exit.await else {
        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
            "launcher.codex_exit_watch_closed",
            json!({
                "codeyProcessId": std::process::id(),
                "runtimeGeneration": runtime_generation,
                "shutdownRequested": false,
            }),
        );
        return;
    };
    #[cfg(any(windows, test))]
    let observed_intent = *exit_state.runtime_intent.borrow();
    #[cfg(any(windows, test))]
    let observed_during_restart = exit_state.restart_in_progress.load(Ordering::Acquire);
    let _operation = loop {
        while exit_state.restart_in_progress.load(Ordering::Acquire) {
            let settled = exit_state.restart_settled.notified();
            if !exit_state.restart_in_progress.load(Ordering::Acquire) {
                break;
            }
            if exit_state.is_shutting_down() {
                return;
            }
            let _ = tokio::time::timeout(Duration::from_millis(250), settled).await;
        }
        let operation = exit_state.runtime_operation.lock().await;
        if !exit_state.restart_in_progress.load(Ordering::Acquire) {
            break operation;
        }
    };
    // 重启期间旧 Codex 的退出不能关闭新一代运行时；只有当前受控
    // Codex 的自然退出才联动关闭 Codey 主进程。
    let current_generation = exit_state.runtime_generation.load(Ordering::Acquire);
    let current_runtime = current_generation == runtime_generation;
    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
        "launcher.codex_exit_observed",
        json!({
            "codeyProcessId": std::process::id(),
            "runtimeGeneration": runtime_generation,
            "currentRuntimeGeneration": current_generation,
            "exit": exit,
            "currentRuntime": current_runtime,
        }),
    );
    if !current_runtime || exit_state.is_shutting_down() {
        return;
    }
    #[cfg(any(windows, test))]
    if let Some(recovery) = recovery
        && crash_recovery::is_confirmed_windows_crash(exit)
        && !observed_during_restart
        && *exit_state.runtime_intent.borrow() == observed_intent
    {
        drop(_operation);
        crash_recovery::recover_codex_exit(
            &exit_state,
            runtime_generation,
            observed_intent,
            exit,
            recovery,
        )
        .await;
        return;
    }
    exit_state.request_shutdown();
}

async fn launch_codey_inner_locked(state: &Arc<AppState>) -> anyhow::Result<Value> {
    launch_codey_inner_locked_for_intent(state, None).await
}

fn ensure_launch_intent(state: &AppState, recovery_intent: Option<u64>) -> Result<(), String> {
    ensure_runtime_can_start(state)?;
    if recovery_intent.is_some_and(|intent| *state.runtime_intent.borrow() != intent) {
        return Err("已取消 Codex 异常退出恢复".to_string());
    }
    Ok(())
}

async fn launch_codey_inner_locked_for_intent(
    state: &Arc<AppState>,
    recovery_intent: Option<u64>,
) -> anyhow::Result<Value> {
    ensure_launch_intent(state, recovery_intent).map_err(anyhow::Error::msg)?;
    if state.failed_runtime_start.lock().await.is_some() {
        // 启动失败也可能留下 Store 激活的进程；确认清理完成后才能恢复配置或重试。
        stop_codey_runtime_locked(state)
            .await
            .map_err(anyhow::Error::msg)?;
    }
    if state.runtime.lock().await.is_some() {
        return Ok(json!({"status":"already_running"}));
    }
    let launch_started = std::time::Instant::now();
    #[cfg(windows)]
    ensure_windows_codex_app_path(state)
        .await
        .map_err(anyhow::Error::msg)?;
    let resolve_app_path_ms = launch_started.elapsed().as_millis() as u64;
    stop_waiting_webhook_watcher(state).await;
    let local_router_enabled = state.config.read().await.local_router_enabled;
    restore_previous_runtime_state(codex_home(), local_router_enabled)
        .await
        .context("恢复上次 Codey 临时 Codex 配置失败")?;
    // 恢复会拿掉上次崩溃留下的运行时表。兼容桩要在这之后写回，Codex
    // 才能在 Codey 没起来时打开旧会话；内容没变时不会再写盘。
    if local_router_enabled
        && let Err(error) = prepare_persistent_router_resume_shim(codex_home()).await
    {
        error_log::record_failure_with_metadata(
            "patch_failed",
            "prepare_persistent_router_resume_shim_at_startup",
            format!("{error:#}"),
            error_log::FailureMetadata {
                stage: Some("startup.prepare_router_resume_shim".to_string()),
                recoverable: Some(true),
            },
            json!({}),
        );
        eprintln!("Codey 启动前写入 codey_router 恢复兼容桩失败：{error:#}");
    }
    let restore_preparation_ms = launch_started.elapsed().as_millis() as u64 - resolve_app_path_ms;
    let routes_started = std::time::Instant::now();
    prepare_routes_for_current_launch(state)
        .await
        .map_err(anyhow::Error::msg)?;
    let routes_ms = routes_started.elapsed().as_millis() as u64;
    let imported_default_route = super::ensure_default_route_imported(state).await;
    let config = sync_provider_models_for_launch(state, imported_default_route).await;
    let model_sync_ms = routes_started.elapsed().as_millis() as u64 - routes_ms;
    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
        "launcher.prelaunch_timings",
        json!({
            "resolveAppPathMs": resolve_app_path_ms,
            "restorePreparationMs": restore_preparation_ms,
            "prepareRoutesMs": routes_ms,
            "modelSyncMs": model_sync_ms,
            "totalMs": launch_started.elapsed().as_millis() as u64,
        }),
    );
    let initial_scan_task = if webhook_watcher_should_run(&config) {
        let initial_event_cache = state
            .recent_session_event_cache
            .lock()
            .await
            .take()
            .unwrap_or_default();
        Some(start_recent_session_scan(initial_event_cache))
    } else {
        None
    };
    if let Err(error) = ensure_launch_intent(state, recovery_intent) {
        reclaim_initial_session_scan(state, initial_scan_task).await;
        return Err(anyhow::Error::msg(error));
    }
    #[cfg(windows)]
    if recovery_intent.is_some() {
        let interactive = crash_recovery::query_current_session().await;
        match interactive {
            Ok(true) => {}
            Ok(false) => {
                reclaim_initial_session_scan(state, initial_scan_task).await;
                return Err(crash_recovery::SessionNotInteractive.into());
            }
            Err(error) => {
                reclaim_initial_session_scan(state, initial_scan_task).await;
                return Err(error.context("启动前无法确认 Windows 会话是否可交互"));
            }
        }
    }
    let handler = make_bridge_handler(state);
    let (runtime, codex_exit) =
        match CodeyRuntime::start(&config, handler, Arc::clone(&state.account_usage_cache)).await {
            Ok(started) => started,
            Err(error) => {
                *state.failed_runtime_start.lock().await =
                    crate::launcher::PendingRuntimeCleanup::from_error(&error);
                reclaim_initial_session_scan(state, initial_scan_task).await;
                return Err(error);
            }
        };
    if ensure_launch_intent(state, recovery_intent).is_err() {
        let stop_error = runtime.stop().await.err();
        if stop_error.is_some() {
            // 保留清理失败的运行时，让显式重启或主进程退出继续回收它。
            *state.runtime.lock().await = Some(Arc::new(runtime));
        }
        reclaim_initial_session_scan(state, initial_scan_task).await;
        return Err(anyhow::Error::msg(stop_error.map_or_else(
            || "已取消本次 Codex 启动".to_string(),
            |error| format!("取消启动时停止刚启动的 Codex 失败：{error}"),
        )));
    }
    *state.runtime.lock().await = Some(Arc::new(runtime));
    let runtime_generation = state.runtime_generation.fetch_add(1, Ordering::AcqRel) + 1;
    crate::olem_manager::after_launch(state, config.managed_olem_enabled(), runtime_generation);
    super::sync_wechat_claw_service(state).await;
    if let Some(initial_scan_task) = initial_scan_task {
        start_waiting_webhook_watcher(state, initial_scan_task).await;
    }
    let exit_state = Arc::clone(state);
    tokio::spawn(forward_codex_exit_to_codey_shutdown(
        exit_state,
        codex_exit,
        runtime_generation,
    ));
    *state.startup_error.write().await = None;
    super::config_apply::confirm_launch(state, &config).await;
    Ok(json!({"status":"running"}))
}

pub(super) async fn launch_codey_inner(state: &Arc<AppState>) -> anyhow::Result<Value> {
    ensure_runtime_can_start(state).map_err(anyhow::Error::msg)?;
    let _operation = state.runtime_operation.lock().await;
    launch_codey_inner_locked(state).await
}

pub async fn launch_codey_runtime(state: &Arc<AppState>) -> anyhow::Result<Value> {
    let result = launch_codey_inner(state).await;
    *state.startup_error.write().await = result.as_ref().err().map(|error| format!("{error:#}"));
    if let Err(error) = &result {
        let message = format!("{error:#}");
        error_log::record_failure_with_metadata(
            "runtime_start_failed",
            "launch_codey_runtime",
            message.clone(),
            error_log::FailureMetadata {
                stage: Some("startup.runtime".to_string()),
                recoverable: Some(error.is::<crate::model_catalog::ContextBudgetCatalogError>()),
            },
            runtime_start_failure_context(state, false, &message).await,
        );
    }
    result
}

async fn runtime_start_failure_context(state: &Arc<AppState>, restart: bool, error: &str) -> Value {
    let config = state.config.read().await;
    let active_profile = config.active_profile();
    let official_profile_count = config
        .profiles
        .iter()
        .filter(|profile| profile.official_account)
        .count();
    let third_party_profile_count = config
        .profiles
        .iter()
        .filter(|profile| !profile.official_account && !profile.is_unconfigured_default())
        .count();
    json!({
        "restart": restart,
        "errorClass": classify_runtime_start_error(error),
        "codexHome": codex_home().to_string_lossy(),
        "codeyConfigPath": state.store.path().to_string_lossy(),
        "configuredCodexAppPath": config.codex_app_path.as_str(),
        "activeProfileId": active_profile.as_ref().map(|profile| profile.id.clone()),
        "activeProfileName": active_profile.as_ref().map(|profile| profile.name.clone()),
        "activeProfileOfficial": active_profile.as_ref().map(|profile| profile.official_account),
        "profileCount": config.profiles.len(),
        "officialProfileCount": official_profile_count,
        "thirdPartyProfileCount": third_party_profile_count,
        "hasThirdPartyRoute": config.has_third_party_route(),
        "routerRequiresOpenaiAuth": config.router_requires_openai_auth(),
        "officialAccountAvailable": config.official_account_available_this_launch,
        "officialAccountStatus": config.official_account_status_this_launch,
        "credentialsIncluded": false,
    })
}

fn classify_runtime_start_error(error: &str) -> &'static str {
    if error.contains("认证诊断：") || error.contains("没有可用的官方账号登录") {
        "official_auth_unavailable"
    } else if error.contains("Codex App") || error.contains("codex.exe") {
        "codex_app_unavailable"
    } else if error.contains("Provider") || error.contains("线路") {
        "provider_route_invalid"
    } else {
        "runtime_start_failed"
    }
}

pub async fn schedule_restart_codey_runtime(state: &Arc<AppState>) -> Result<Value, String> {
    let mut restart_task = state.restart_task.lock().await;
    ensure_runtime_can_start(state)?;
    if state.restart_in_progress.swap(true, Ordering::AcqRel) {
        return Ok(json!({"status":"already_restarting"}));
    }
    state.cancel_pending_runtime_recovery();

    let (cancel, cancel_rx) = oneshot::channel();
    let restart_state = Arc::clone(state);
    let task = tokio::spawn(async move {
        let _restart_guard = RestartInProgressGuard {
            state: Arc::clone(&restart_state),
        };
        run_scheduled_restart(restart_state, cancel_rx).await;
    });
    *restart_task = Some(ScheduledRestart { cancel, task });

    Ok(json!({"status":"restarting"}))
}

async fn run_scheduled_restart(restart_state: Arc<AppState>, mut cancel: oneshot::Receiver<()>) {
    tokio::select! {
        // The request originates inside the Codex renderer. Let the bridge
        // deliver its response before stopping the renderer that owns it.
        _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        _ = &mut cancel => return,
    }
    if restart_state.is_shutting_down() {
        return;
    }

    #[cfg(test)]
    restart_state.restart_operation_pending.notify_one();
    let _operation = tokio::select! {
        operation = restart_state.runtime_operation.lock() => operation,
        _ = &mut cancel => return,
    };
    if restart_state.is_shutting_down() {
        return;
    }

    if let Err(error) = stop_codey_runtime_locked(&restart_state).await {
        error_log::record_failure(
            "runtime_restart_failed",
            "stop_runtime_for_restart",
            error.clone(),
            json!({}),
        );
        *restart_state.startup_error.write().await = Some(error);
        return;
    }
    restart_state
        .runtime_generation
        .fetch_add(1, Ordering::AcqRel);
    if restart_state.is_shutting_down() {
        return;
    }

    let mut launch = launch_codey_inner_locked(&restart_state).await;
    // 自定义上下文预算缺少可用的运行时模型目录时，重启同样无法完成。
    // 征询用户后清空预算并重试一次，避免仅因为预算问题关闭整个 Codey。
    if let Err(error) = &launch
        && error.is::<crate::model_catalog::ContextBudgetCatalogError>()
    {
        let reason = format!("{error:#}");
        match super::recover_default_context_budgets_for_launch(&restart_state, &reason).await {
            Ok(true) => {
                if restart_state.is_shutting_down() {
                    return;
                }
                launch = launch_codey_inner_locked(&restart_state).await;
            }
            Ok(false) => {}
            Err(recovery_error) => {
                error_log::record_failure(
                    "context_recovery",
                    "recover_default_context_budgets_for_restart",
                    recovery_error.clone(),
                    json!({}),
                );
                eprintln!("Codey 恢复默认上下文预算失败：{recovery_error}");
            }
        }
    }
    *restart_state.startup_error.write().await =
        launch.as_ref().err().map(|error| format!("{error:#}"));
    let Err(error) = launch else {
        return;
    };
    let context_recovery = error.is::<crate::model_catalog::ContextBudgetCatalogError>();
    let error = format!("{error:#}");
    error_log::record_failure_with_metadata(
        "runtime_restart_failed",
        "launch_runtime_after_restart",
        error.clone(),
        error_log::FailureMetadata {
            stage: Some("startup.runtime".to_string()),
            recoverable: Some(context_recovery),
        },
        runtime_start_failure_context(&restart_state, true, &error).await,
    );
    eprintln!("Codey 自动重启 Codex 失败：{error}");
    restart_state.request_shutdown_with_reason(super::AppShutdownReason::RuntimeRestartFailed);
}

async fn stop_codey_runtime_locked(state: &Arc<AppState>) -> Result<Value, String> {
    super::stop_wechat_claw_service(state).await;
    stop_waiting_webhook_watcher(state).await;
    let cleaned_failed_start =
        cleanup_pending_runtime_start_with(state, |pending| async move { pending.stop().await })
            .await?;
    let runtime = state.runtime.lock().await.take();
    if let Some(runtime) = runtime {
        if let Err(error) = runtime.stop().await {
            *state.runtime.lock().await = Some(runtime);
            return Err(format!("{error:#}"));
        }
    } else if !cleaned_failed_start {
        let local_router_enabled = state.config.read().await.local_router_enabled;
        restore_previous_runtime_state(codex_home(), local_router_enabled)
            .await
            .map_err(|error| error.to_string())?;
    }
    *state.startup_error.write().await = None;
    Ok(json!({"status":"stopped"}))
}

pub(crate) async fn cleanup_pending_runtime_start_with<F>(
    state: &Arc<AppState>,
    stop: impl FnOnce(Arc<crate::launcher::PendingRuntimeCleanup>) -> F,
) -> Result<bool, String>
where
    F: std::future::Future<Output = anyhow::Result<()>>,
{
    let pending = state.failed_runtime_start.lock().await.take();
    let cleaned_failed_start = pending.is_some();
    if let Some(pending) = pending
        && let Err(error) = stop(Arc::clone(&pending)).await
    {
        *state.failed_runtime_start.lock().await = Some(pending);
        return Err(format!("{error:#}"));
    }
    Ok(cleaned_failed_start)
}

pub async fn stop_codey_runtime(state: &Arc<AppState>) -> Result<Value, String> {
    begin_shutdown(state).await;
    let _operation = state.runtime_operation.lock().await;
    stop_codey_runtime_locked(state).await
}

pub(crate) async fn reap_runtime_child_before_exit(state: &Arc<AppState>) -> Result<(), String> {
    let _operation = state.runtime_operation.lock().await;
    let pending = state.failed_runtime_start.lock().await.clone();
    if let Some(pending) = pending {
        pending
            .reap_owned_child_before_exit()
            .await
            .map_err(|error| format!("{error:#}"))?;
    }
    let runtime = state.runtime.lock().await.clone();
    if let Some(runtime) = runtime {
        runtime
            .reap_owned_child_before_exit()
            .await
            .map_err(|error| format!("{error:#}"))?;
    }
    Ok(())
}

pub(crate) async fn cleanup_failed_runtime_start(state: &Arc<AppState>) -> Result<Value, String> {
    // Recovery retries within this process, so do not mark the app as shutting down.
    let _operation = state.runtime_operation.lock().await;
    stop_codey_runtime_locked(state).await
}

pub async fn begin_shutdown(state: &Arc<AppState>) {
    state.shutting_down.store(true, Ordering::Release);
    state.cancel_pending_runtime_recovery();
    let restart = state.restart_task.lock().await.take();
    if let Some(ScheduledRestart { cancel, task }) = restart {
        let _ = cancel.send(());
        if let Err(error) = task.await {
            error_log::record_failure(
                "runtime_restart_failed",
                "cancel_runtime_restart_during_shutdown",
                error.to_string(),
                json!({}),
            );
        }
    }
    state.restart_in_progress.store(false, Ordering::Release);
}

#[cfg(test)]
mod version_cache_tests;

#[cfg(test)]
mod tests {
    use std::sync::{Arc, atomic::Ordering};
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::{
        classify_runtime_start_error, forward_codex_exit_to_codey_shutdown,
        runtime_feature_status_value, runtime_start_failure_context,
    };
    use crate::commands::{AppShutdownReason, AppState};
    use crate::config::{CodeyConfig, ProviderProfile};

    #[test]
    fn remote_compaction_status_separates_saved_and_running_capabilities() {
        use super::remote_compaction_status_value;
        use serde_json::json;

        let mut route = ProviderProfile::new("Relay");
        route.id = "relay".into();
        route.base_url = "https://relay.example/v1".into();
        let local = CodeyConfig {
            local_router_enabled: true,
            profiles: vec![route],
            ..CodeyConfig::default()
        };
        let mut remote = local.clone();
        remote.profiles[0].supports_remote_compaction = true;
        let mut unmanaged = remote.clone();
        unmanaged.local_router_enabled = false;
        for (saved, applied, configured, active, restart) in [
            (&remote, None, true, json!(null), false),
            // 统一 Provider 后，线路原生压缩能力变化由网关热切换，不再要求重启。
            (&remote, Some(&local), true, json!(false), false),
            (&local, Some(&remote), false, json!(true), false),
            (&remote, Some(&remote), true, json!(true), false),
            (&local, Some(&local), false, json!(false), false),
            (&unmanaged, Some(&remote), false, json!(true), true),
            (&remote, Some(&unmanaged), true, json!(null), true),
            (&unmanaged, Some(&unmanaged), false, json!(null), false),
        ] {
            let value = remote_compaction_status_value(saved, applied);
            assert_eq!(value["configured"], configured);
            assert_eq!(value["active"], active);
            assert_eq!(value["restartRequired"], restart);
        }
        let value = remote_compaction_status_value(&local, Some(&remote));
        assert_eq!(
            value["blockingRoutes"],
            json!([{
                "routeId": "relay", "routeName": "Relay", "reason": "未开启远程压缩"
            }])
        );
    }

    #[test]
    fn runtime_feature_status_has_a_stable_public_json_contract() {
        assert_eq!(
            runtime_feature_status_value(true, None, false, 2),
            serde_json::json!({
                "olemActive": true,
                "olemStartupError": null,
                "subagentOptimizationActive": false,
                "notificationChannelsActive": true,
                "activeNotificationChannelCount": 2,
            })
        );
        let skipped = runtime_feature_status_value(false, Some("本地 Olem 文件已更改"), true, 0);
        assert_eq!(skipped["olemActive"], false);
        assert_eq!(skipped["olemStartupError"], "本地 Olem 文件已更改");
        assert_eq!(
            skipped["notificationChannelsActive"],
            serde_json::Value::Bool(false)
        );
    }

    #[tokio::test]
    async fn runtime_status_keeps_one_launch_id_per_codey_process() {
        let state = Arc::new(AppState::default());
        let first = super::runtime_status(&state).await.unwrap()["codeyLaunchId"].clone();
        let launch_id = first.as_str().expect("launch id must be a string");

        assert!(launch_id.starts_with(&format!("{}-", std::process::id())));
        assert_eq!(
            super::runtime_status(&Arc::new(AppState::default()))
                .await
                .unwrap()["codeyLaunchId"],
            first
        );
    }

    #[tokio::test]
    async fn runtime_start_failure_context_is_complete_and_does_not_include_credentials() {
        let state = Arc::new(AppState::default());
        let mut relay = ProviderProfile::new("Relay");
        relay.id = "relay".into();
        relay.base_url = "https://relay.example/v1".into();
        relay.api_key = "sk-private-runtime-key".into();
        relay.normalize();
        *state.config.write().await = CodeyConfig {
            active_profile_id: relay.id.clone(),
            profiles: vec![relay],
            ..CodeyConfig::default()
        }
        .normalize();

        let context = runtime_start_failure_context(
            &state,
            true,
            "当前 Codex 没有可用的官方账号登录。认证诊断：not logged in",
        )
        .await;
        let serialized = serde_json::to_string(&context).unwrap();

        assert_eq!(context["restart"], true);
        assert_eq!(context["errorClass"], "official_auth_unavailable");
        assert_eq!(context["activeProfileId"], "relay");
        assert_eq!(context["thirdPartyProfileCount"], 1);
        assert_eq!(context["credentialsIncluded"], false);
        assert!(context["codexHome"].is_string());
        assert!(context["codeyConfigPath"].is_string());
        assert!(!serialized.contains("sk-private-runtime-key"));
        assert!(!serialized.contains("relay.example"));
    }

    #[test]
    fn runtime_start_error_classification_is_stable() {
        assert_eq!(
            classify_runtime_start_error("没有可用的官方账号登录"),
            "official_auth_unavailable"
        );
        assert_eq!(
            classify_runtime_start_error("找不到 Codex App"),
            "codex_app_unavailable"
        );
        assert_eq!(
            classify_runtime_start_error("线路配置无效"),
            "provider_route_invalid"
        );
        assert_eq!(classify_runtime_start_error("boom"), "runtime_start_failed");
    }

    #[tokio::test]
    async fn current_codex_exit_requests_codey_shutdown() {
        let state = Arc::new(AppState::default());
        state.runtime_generation.store(7, Ordering::Release);
        let (exit_tx, exit_rx) = oneshot::channel();
        let watcher = tokio::spawn(forward_codex_exit_to_codey_shutdown(
            Arc::clone(&state),
            exit_rx,
            7,
        ));

        exit_tx
            .send(crate::launcher::CodexExit {
                platform: std::env::consts::OS,
                exit_code: Some(0),
            })
            .expect("signal Codex exit");
        let reason = tokio::time::timeout(Duration::from_secs(1), state.wait_for_shutdown())
            .await
            .expect("Codey shutdown was not requested after Codex exited");
        watcher.await.expect("Codex exit forwarding task failed");

        assert_eq!(reason, AppShutdownReason::CodexExited);
        assert!(state.is_shutting_down());
    }

    #[tokio::test]
    async fn stale_codex_exit_does_not_shutdown_a_new_runtime_generation() {
        let state = Arc::new(AppState::default());
        state.runtime_generation.store(8, Ordering::Release);
        let (exit_tx, exit_rx) = oneshot::channel();
        let watcher = tokio::spawn(forward_codex_exit_to_codey_shutdown(
            Arc::clone(&state),
            exit_rx,
            7,
        ));

        exit_tx
            .send(crate::launcher::CodexExit {
                platform: std::env::consts::OS,
                exit_code: Some(0),
            })
            .expect("signal stale Codex exit");
        watcher.await.expect("Codex exit forwarding task failed");

        assert!(!state.is_shutting_down());
        assert!(
            tokio::time::timeout(Duration::from_millis(25), state.wait_for_shutdown())
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn closed_codex_exit_watch_does_not_request_shutdown() {
        let state = Arc::new(AppState::default());
        state.runtime_generation.store(7, Ordering::Release);
        let (exit_tx, exit_rx) = oneshot::channel();
        drop(exit_tx);

        forward_codex_exit_to_codey_shutdown(Arc::clone(&state), exit_rx, 7).await;

        assert!(!state.is_shutting_down());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), state.wait_for_shutdown())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn runtime_restart_failure_keeps_its_shutdown_reason() {
        let state = Arc::new(AppState::default());
        state.request_shutdown_with_reason(AppShutdownReason::RuntimeRestartFailed);
        // A late natural-exit notification must not replace the failure cause.
        state.request_shutdown();
        assert_eq!(
            state.wait_for_shutdown().await,
            AppShutdownReason::RuntimeRestartFailed
        );
        assert!(state.is_shutting_down());
    }
}
