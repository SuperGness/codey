use std::collections::HashMap;
#[cfg(all(test, windows))]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc, Mutex as BlockingMutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::Duration;

mod config_apply;
mod config_repair;
mod extensions;
mod models;
mod native_plugins;
mod official_accounts;
mod plugins;
mod prompt_optimization;
mod runtime;
mod storage_cleanup;
mod updates;
mod webhooks;
mod wechat_claw;

#[cfg(windows)]
use codey_runtime_core::app_paths::{
    build_codex_executable, normalize_codex_app_path_checked,
    resolve_validated_codex_app_dir_with_saved_checked,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, RwLock, oneshot, watch};

pub(crate) use models::{
    config_requires_codey_catalog_on_disk, native_subagent_model_state, native_upstream_model,
};
#[cfg(test)]
use models::{
    config_with_current_provider_models, config_with_launch_pinned_transport,
    model_catalog_config_for_runtime, preserve_selected_third_party_models,
    preserve_selected_third_party_models_except, provider_route_requires_restart,
    renderer_model_catalog_value, should_refresh_model_catalog,
    startup_model_sync_models_or_fallback, sync_provider_state_with,
    validate_deleted_third_party_models, validate_manual_model_selection,
};
use models::{
    current_model_state_async, current_provider_status_async,
    native_web_search_capability_requires_restart, reconcile_subagent_models_for_mode,
    runtime_renderer_model_catalog, runtime_supports_current_routes_for_hot_reload,
    sync_current_third_party_provider_state, sync_provider_models_for_launch,
    websocket_transport_requires_restart,
};
use prompt_optimization::{
    fetch_prompt_optimization_models_command, optimize_prompt_command,
    test_prompt_optimization_command,
};
#[cfg(all(test, unix))]
pub(crate) use runtime::cleanup_pending_runtime_start_with;
use runtime::runtime_status_with_options;
#[cfg(test)]
use runtime::{begin_shutdown, launch_codey_inner};
pub(crate) use runtime::{cleanup_failed_runtime_start, reap_runtime_child_before_exit};
pub use runtime::{
    launch_codey_runtime, runtime_status, schedule_restart_codey_runtime, stop_codey_runtime,
};
use updates::current_update_platform;
#[cfg(test)]
pub(crate) use updates::{UpdateAssetInfo, UpdateCheck, mark_update_downloading_for_test};
pub(crate) use updates::{
    UpdateCandidate, UpdateDownload, check_for_update_candidate, download_update_candidate,
    is_update_path_actively_downloading, start_downloaded_update,
};
#[cfg(test)]
use updates::{UpdateManifest, assess_update_manifest, current_update_arch};
use webhooks::{sync_waiting_webhook_watcher, test_notification_channel};
use wechat_claw::{
    WechatClawLoginState, WechatClawSessionGuard, WechatClawSyncHandle,
    pause_wechat_claw_notification_channel, poll_wechat_claw_login,
    refresh_wechat_claw_channel_context, start_wechat_claw_login, stop_wechat_claw_service,
    sync_wechat_claw_service, wechat_claw_login_http_client_builder,
    wechat_claw_notification_cooldown_remaining,
};

use crate::account_usage;
use crate::cdp;
use crate::codex_config::{
    OlemStatus, codex_home, olem_status, reconcile_runtime_subagent_roles, unmanage_olem,
};
use crate::codex_provider;
use crate::codex_provider::OfficialAccountProfileStatus;
use crate::config::{
    CodeyConfig, ConfigStore, LaunchOfficialAccountStatus, MAX_ROUTE_NAME_CHARS,
    PromptOptimizationConfig, ProviderProfile, SUBAGENT_ROLE_DEFAULT, SUBAGENT_ROLE_IDS,
    SubagentRoleConfig, validate_provider_profiles,
};
use crate::error_log;
#[cfg(windows)]
use crate::launcher::{CODEX_APP_NOT_FOUND_ERROR, CODEX_APP_PATH_INVALID_ERROR};
use crate::launcher::{CodeyRuntime, RuntimeSubagentConfig};
use crate::message_delete::delete_messages_persistently;
use crate::model_catalog;
use crate::model_id;
use crate::notifications::NotificationChannelConfig;
use crate::official_accounts::OfficialAccountStore;
use crate::pending_approval;
use crate::route_request_log::RouteRequestLogQuery;
use crate::route_request_log::RouteRequestLogReconfigure;
use crate::session_metadata;
use crate::session_transfer;

const STARTUP_PROVIDER_MODEL_SYNC_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_VISIBLE_SESSION_TIMESTAMPS: usize = 200;

pub struct AppState {
    pub store: ConfigStore,
    pub config: RwLock<CodeyConfig>,
    pub(crate) olem: crate::olem_manager::Manager,
    config_write_lock: Mutex<()>,
    provider_model_sync_lock: Mutex<()>,
    config_apply: BlockingMutex<config_apply::ApplyQueue>,
    model_delivery_lock: Mutex<()>,
    /// Captured when the state is created on the Codey runtime. Plugin route
    /// changes arrive on plugin threads, which cannot see that runtime via
    /// `Handle::try_current`.
    runtime_handle: Option<tokio::runtime::Handle>,
    /// 官方账号授权、更新检查与模型拉取共用的客户端；证书加载与启动准备并行。
    http_client: tokio::sync::OnceCell<crate::system_proxy_client::SystemProxyClient>,
    /// Official token refresh clients keyed by account proxy URL.
    official_proxied_clients: BlockingMutex<HashMap<String, reqwest::Client>>,
    #[cfg(test)]
    pub webhook_http_client_override: Option<reqwest::Client>,
    #[cfg(test)]
    notification_codex_home: Option<PathBuf>,
    /// Built on first use: the login/sync client is only needed for WeChat
    /// ClawBot flows, and constructing a reqwest client loads the system root
    /// certificates, which is measurable on the startup path.
    wechat_claw_login_http_client:
        std::sync::OnceLock<crate::system_proxy_client::SystemProxyClient>,
    /// Official-account resolution started before the update check so the two
    /// startup waits overlap.
    official_account_probe_prewarm: Mutex<Option<OfficialAccountProbePrewarm>>,
    official_account_logins: Mutex<crate::official_accounts::LoginSessions>,
    /// SIWC 授权会话与 Codex 登录共用同一回调端口，两边同时只允许一条进行。
    official_siwc_logins: Mutex<crate::official_accounts::SiwcLoginSessions>,
    account_usage_cache: Arc<account_usage::AccountUsageCaches>,
    pub runtime: Mutex<Option<Arc<CodeyRuntime>>>,
    pub(crate) failed_runtime_start: Mutex<Option<Arc<crate::launcher::PendingRuntimeCleanup>>>,
    runtime_operation: Mutex<()>,
    #[cfg(test)]
    slow_apply_test: slow_apply_tests::TestHooks,
    pub startup_error: RwLock<Option<String>>,
    /// Kept apart from `startup_error`, which each launch overwrites and hot
    /// reloads treat as an untrusted runtime.
    config_load_error: Option<String>,
    available_update: RwLock<Option<updates::UpdateCheck>>,
    update_candidate_cache: Mutex<Option<updates::CachedUpdateCandidate>>,
    codex_app_version_cache: Mutex<Option<runtime::CodexAppVersionCache>>,
    restart_in_progress: AtomicBool,
    shutting_down: AtomicBool,
    restart_task: Mutex<Option<ScheduledRestart>>,
    pub(crate) runtime_generation: AtomicU64,
    runtime_intent: watch::Sender<u64>,
    #[cfg(any(windows, test))]
    codex_crash_recovery: Mutex<runtime::CrashRecoveryBudget>,
    session_titles: RwLock<HashMap<String, String>>,
    session_metadata_cache: BlockingMutex<session_metadata::SessionMetadataCache>,
    notification_title_cache: BlockingMutex<webhooks::NotificationTitleCache>,
    notification_title_query: Arc<tokio::sync::Semaphore>,
    #[cfg(test)]
    session_metadata_cache_contended: Notify,
    notification_waiting_snapshot: RwLock<webhooks::WaitingNotificationSnapshot>,
    notification_outbox: tokio::sync::OnceCell<crate::notifications::outbox::Outbox>,
    notification_delivery_wake: Notify,
    notification_delivery_stop: watch::Sender<bool>,
    recent_session_event_cache: Mutex<Option<pending_approval::RecentSessionEventCache>>,
    wechat_claw_logins: Mutex<WechatClawLoginState>,
    wechat_claw_sync: Mutex<Option<WechatClawSyncHandle>>,
    wechat_claw_sync_update: Mutex<()>,
    wechat_claw_session_guard: Mutex<WechatClawSessionGuard>,
    waiting_watcher_shutdown: Mutex<Option<oneshot::Sender<()>>>,
    waiting_watcher_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    waiting_watcher_sync: Mutex<()>,
    session_scan_wake: Arc<Notify>,
    restart_settled: Notify,
    #[cfg(test)]
    restart_operation_pending: Notify,
    shutdown_reason: watch::Sender<Option<AppShutdownReason>>,
    storage_cleanup_scan: Mutex<Option<storage_cleanup::ActiveStorageScan>>,
    storage_cleanup_snapshot: Mutex<Option<crate::storage_cleanup::ScanSnapshot>>,
}

struct OfficialAccountProbePrewarm {
    task: tokio::task::JoinHandle<anyhow::Result<crate::codex_provider::OfficialAccountLaunch>>,
}

struct ScheduledRestart {
    cancel: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

struct RestartInProgressGuard {
    state: Arc<AppState>,
}

impl Drop for RestartInProgressGuard {
    fn drop(&mut self) {
        self.state
            .restart_in_progress
            .store(false, Ordering::Release);
        self.state.restart_settled.notify_waiters();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppShutdownReason {
    CodexExited,
    InstallUpdate,
    RuntimeRestartFailed,
}

/// An unreadable config falls back to defaults for this launch. The broken
/// files are copied aside first because saving the defaults rotates them
/// through the backup chain.
fn load_config_or_defaults(store: &ConfigStore) -> (CodeyConfig, Option<String>) {
    let error = match store.load() {
        Ok(config) => return (config, None),
        Err(error) => error,
    };
    let preserved = store.preserve_unreadable();
    let preserved = if preserved.is_empty() {
        String::new()
    } else {
        let paths = preserved
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("、");
        format!("；原文件已另存为：{paths}")
    };
    let message = format!(
        "Codey 配置无法读取，已使用安全默认值启动；请先检查或恢复配置文件：{error:#}{preserved}"
    );
    error_log::record_failure(
        "config_load_failed",
        "load_codey_config_at_startup",
        message.clone(),
        json!({ "path": store.path().display().to_string() }),
    );
    (CodeyConfig::default(), Some(message))
}

fn shared_http_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .user_agent(format!("Codey/{}", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(5))
}

impl Default for AppState {
    fn default() -> Self {
        Self::with_store(ConfigStore::default())
    }
}

impl AppState {
    fn with_store(store: ConfigStore) -> Self {
        let (config, config_load_error) = load_config_or_defaults(&store);
        let (shutdown_reason, _) = watch::channel(None);
        Self {
            store,
            config: RwLock::new(config),
            olem: crate::olem_manager::Manager::default(),
            config_write_lock: Mutex::new(()),
            provider_model_sync_lock: Mutex::new(()),
            config_apply: BlockingMutex::new(config_apply::ApplyQueue::default()),
            model_delivery_lock: Mutex::new(()),
            runtime_handle: tokio::runtime::Handle::try_current().ok(),
            http_client: tokio::sync::OnceCell::new(),
            official_proxied_clients: BlockingMutex::new(HashMap::new()),
            #[cfg(test)]
            webhook_http_client_override: None,
            #[cfg(test)]
            notification_codex_home: None,
            wechat_claw_login_http_client: std::sync::OnceLock::new(),
            official_account_probe_prewarm: Mutex::new(None),
            official_account_logins: Mutex::new(crate::official_accounts::LoginSessions::default()),
            official_siwc_logins: Mutex::new(crate::official_accounts::SiwcLoginSessions::default()),
            account_usage_cache: Arc::new(account_usage::AccountUsageCaches::default()),
            runtime: Mutex::new(None),
            failed_runtime_start: Mutex::new(None),
            runtime_operation: Mutex::new(()),
            #[cfg(test)]
            slow_apply_test: slow_apply_tests::TestHooks::default(),
            startup_error: RwLock::new(None),
            config_load_error,
            available_update: RwLock::new(None),
            update_candidate_cache: Mutex::new(None),
            codex_app_version_cache: Mutex::new(None),
            restart_in_progress: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            restart_task: Mutex::new(None),
            runtime_generation: AtomicU64::new(0),
            runtime_intent: watch::channel(0).0,
            #[cfg(any(windows, test))]
            codex_crash_recovery: Mutex::new(runtime::CrashRecoveryBudget::default()),
            session_titles: RwLock::new(HashMap::new()),
            session_metadata_cache: BlockingMutex::new(
                session_metadata::SessionMetadataCache::default(),
            ),
            notification_title_cache: BlockingMutex::new(Default::default()),
            notification_title_query: Arc::new(tokio::sync::Semaphore::new(1)),
            #[cfg(test)]
            session_metadata_cache_contended: Notify::new(),
            notification_waiting_snapshot: RwLock::new(Default::default()),
            notification_outbox: tokio::sync::OnceCell::new(),
            notification_delivery_wake: Notify::new(),
            notification_delivery_stop: watch::channel(false).0,
            recent_session_event_cache: Mutex::new(Some(
                pending_approval::RecentSessionEventCache::default(),
            )),
            wechat_claw_logins: Mutex::new(WechatClawLoginState::default()),
            wechat_claw_sync: Mutex::new(None),
            wechat_claw_sync_update: Mutex::new(()),
            wechat_claw_session_guard: Mutex::new(WechatClawSessionGuard::default()),
            waiting_watcher_shutdown: Mutex::new(None),
            waiting_watcher_task: Mutex::new(None),
            waiting_watcher_sync: Mutex::new(()),
            session_scan_wake: Arc::new(Notify::new()),
            restart_settled: Notify::new(),
            #[cfg(test)]
            restart_operation_pending: Notify::new(),
            shutdown_reason,
            storage_cleanup_scan: Mutex::new(None),
            storage_cleanup_snapshot: Mutex::new(None),
        }
    }

    pub(crate) async fn http_client(
        &self,
    ) -> Result<&crate::system_proxy_client::SystemProxyClient, String> {
        self.http_client
            .get_or_try_init(|| async {
                crate::system_proxy_client::SystemProxyClient::new(shared_http_client_builder)
                    .await
                    .map_err(|error| format!("创建共享 HTTP 客户端失败：{error:#}"))
            })
            .await
    }
}

fn bridge_string(payload: &Value, name: &str) -> String {
    payload
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn bridge_u64(payload: &Value, name: &str) -> Option<u64> {
    payload.get(name).and_then(Value::as_u64)
}

fn bridge_string_array(payload: &Value, name: &str, limit: usize) -> Vec<String> {
    payload
        .get(name)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .take(limit)
        .map(ToString::to_string)
        .collect()
}

impl AppState {
    /// Codey's own store of ChatGPT accounts, kept next to the config file.
    pub(crate) fn official_accounts(&self) -> OfficialAccountStore {
        OfficialAccountStore::for_config_path(self.store.path())
    }

    /// Starts resolving the default official account in the background. The
    /// next `prepare_routes_for_current_launch` consumes the result.
    pub async fn prewarm_official_account_probe(&self) {
        let home = codex_home().to_path_buf();
        let accounts = self.official_accounts();
        let task = tokio::task::spawn_blocking(move || {
            crate::codex_provider::OfficialAccountLaunch::resolve(&home, &accounts)
        });
        *self.official_account_probe_prewarm.lock().await =
            Some(OfficialAccountProbePrewarm { task });
    }

    async fn take_official_account_probe_prewarm(
        &self,
    ) -> Option<tokio::task::JoinHandle<anyhow::Result<crate::codex_provider::OfficialAccountLaunch>>>
    {
        let prewarm = self.official_account_probe_prewarm.lock().await.take()?;
        Some(prewarm.task)
    }

    /// iLink 地址随渠道变化，按任意主机判定系统代理是否变化。
    pub(crate) async fn wechat_claw_login_http_client(&self) -> reqwest::Client {
        self.wechat_claw_login_http_client
            .get_or_init(|| {
                crate::system_proxy_client::SystemProxyClient::new_blocking(
                    wechat_claw_login_http_client_builder,
                )
                .expect("create WeChat ClawBot login HTTP client")
            })
            .current_for_any_host()
            .await
    }

    pub fn request_shutdown(&self) {
        self.request_shutdown_with_reason(AppShutdownReason::CodexExited);
    }

    pub fn request_update_shutdown(&self) {
        self.request_shutdown_with_reason(AppShutdownReason::InstallUpdate);
    }

    fn request_shutdown_with_reason(&self, reason: AppShutdownReason) {
        self.shutting_down.store(true, Ordering::Release);
        self.cancel_pending_runtime_recovery();
        self.shutdown_reason.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(reason);
            true
        });
    }

    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    fn cancel_pending_runtime_recovery(&self) {
        self.runtime_intent
            .send_modify(|intent| *intent = intent.wrapping_add(1));
    }

    pub async fn wait_for_shutdown(&self) -> AppShutdownReason {
        let mut shutdown_reason = self.shutdown_reason.subscribe();
        loop {
            if let Some(reason) = *shutdown_reason.borrow_and_update() {
                return reason;
            }
            if shutdown_reason.changed().await.is_err() {
                return AppShutdownReason::CodexExited;
            }
        }
    }

    pub async fn bridge_request(self: &Arc<Self>, path: String, payload: Value) -> Value {
        if let Some(command) = path.strip_prefix("/api/") {
            return invoke_api(self, command, payload).await;
        }
        match path.as_str() {
            "/settings/get" => {
                let config = self.config.read().await;
                serde_json::to_value(redacted_config(&config))
                    .expect("CodeyConfig must be JSON-serializable")
            }
            "/codex-model-catalog" => runtime_renderer_model_catalog(self)
                .await
                .unwrap_or_else(api_error_message),
            "/backend/status" => {
                let mut value = runtime_status(self).await.unwrap_or_else(api_error_message);
                if let Some(object) = value.as_object_mut() {
                    object.insert("status".into(), Value::String("ok".into()));
                }
                value
            }
            "/backend/health" => json!({"status":"ok"}),
            "/account/usage" => account_usage_snapshot(self).await,
            "/session/wake-watcher" => {
                self.session_scan_wake.notify_one();
                json!({"status":"ok"})
            }
            "/session/portable-compaction/interrupt" => {
                let runtime = self.runtime.lock().await.clone();
                match runtime {
                    Some(runtime) => runtime
                        .interrupt_portable_compaction(&payload)
                        .await
                        .unwrap_or_else(api_error_message),
                    None => api_error_message(anyhow::anyhow!("Codex 尚未启动")),
                }
            }
            "/session/portable-compaction/prepare"
            | "/session/portable-compaction/status"
            | "/session/portable-compaction/cancel"
            | "/session/portable-compaction/confirm" => {
                let runtime = self.runtime.lock().await.clone();
                let operation = path.rsplit('/').next().unwrap_or_default().to_owned();
                blocking_value("准备会话摘要", move || {
                    runtime
                        .ok_or_else(|| anyhow::anyhow!("Codex 尚未启动"))
                        .and_then(|runtime| runtime.portable_compaction(&operation, &payload))
                })
                .await
            }
            _ => self.session_request(&path, payload).await.unwrap_or_else(|message| json!({
                "status":"failed","code":"invalid_argument","message":format!("{path} 参数错误：{message}")
            })),
        }
    }

    async fn session_request(
        self: &Arc<Self>,
        path: &str,
        mut payload: Value,
    ) -> Result<Value, String> {
        Ok(match path {
            "/session/stats" => {
                if payload.get("sessionId").is_none() && payload.get("threadId").is_some() {
                    return Err("需要字段 \"sessionId\"，检测到误传了 \"threadId\"".into());
                }
                if let Some(raw) = payload.get("sessionId")
                    && !raw.is_null()
                    && !raw.is_string()
                {
                    return Err("\"sessionId\" 必须是字符串".into());
                }
                let session_id = bridge_string(&payload, "sessionId");
                if session_id.is_empty() {
                    return Ok(json!({"status":"ok", "stats": null}));
                }
                let runtime = self.runtime.lock().await.clone();
                let runtime_stats =
                    runtime.and_then(|runtime| runtime.conversation_stats_registry());
                blocking_value("读取会话统计", move || {
                    let stats = crate::conversation_stats::snapshot_with_history(
                        codex_home(),
                        &session_id,
                        runtime_stats,
                    )?;
                    Ok(json!({"status":"ok", "stats": stats}))
                })
                .await
            }
            "/session/model" => {
                if payload.get("threadId").is_none() && payload.get("sessionId").is_some() {
                    return Err("需要字段 \"threadId\"，检测到误传了 \"sessionId\"".into());
                }
                let thread_id = string_argument(&payload, "threadId")?;
                let home = codex_home();
                blocking_value("读取会话模型", move || {
                    crate::session_model::read(home, &thread_id)
                })
                .await
            }
            "/session/titles" => cache_session_titles(self, &payload).await?,
            "/session/timestamps" => {
                let session_ids =
                    bridge_string_array(&payload, "sessionIds", MAX_VISIBLE_SESSION_TIMESTAMPS);
                let home = codex_home();
                match with_session_metadata_cache(
                    self,
                    "读取侧边栏会话时间",
                    move |cache| cache.resolve_session_timestamps(home, &session_ids),
                )
                .await
                {
                    Ok(timestamps) => json!({"status":"ok", "timestamps": timestamps}),
                    Err(error) => api_error_message(error),
                }
            }
            "/session/export/start" => {
                let session_id = string_argument(&payload, "sessionId")?;
                let home = codex_home();
                blocking_value("准备会话导出", move || {
                    session_transfer::start_export_transfer(home, &session_id)
                })
                .await
            }
            "/session/export/chunk" => {
                let transfer_id = string_argument(&payload, "transferId")?;
                let offset = bridge_u64(&payload, "offset").ok_or("offset 必须是非负整数")?;
                let home = codex_home();
                blocking_value("读取会话导出分块", move || {
                    session_transfer::read_export_transfer_chunk(home, &transfer_id, offset)
                })
                .await
            }
            "/session/export/finish" | "/session/export/abort" => {
                let transfer_id = string_argument(&payload, "transferId")?;
                let home = codex_home();
                blocking_value("清理会话导出", move || {
                    session_transfer::finish_export_transfer(home, &transfer_id)?;
                    Ok(json!({"status": "ok"}))
                })
                .await
            }
            "/session/import/start" => {
                let home = codex_home();
                blocking_value("准备会话导入", move || {
                    session_transfer::start_import_transfer(home)
                })
                .await
            }
            "/session/import/chunk" => {
                let transfer_id = string_argument(&payload, "transferId")?;
                let data = match payload.get_mut("data").map(Value::take) {
                    Some(Value::String(data)) if !data.is_empty() => data,
                    _ => return Err("data 必须是非空 Base64 字符串".into()),
                };
                let offset = bridge_u64(&payload, "offset").ok_or("offset 必须是非负整数")?;
                let home = codex_home();
                blocking_value("写入会话导入分块", move || {
                    session_transfer::append_import_transfer_chunk(
                        home,
                        &transfer_id,
                        offset,
                        &data,
                    )
                })
                .await
            }
            "/session/import/finish" => {
                let transfer_id = string_argument(&payload, "transferId")?;
                let project_path = optional_argument::<Option<String>>(&payload, "projectPath")?
                    .flatten()
                    .unwrap_or_default();
                let home = codex_home();
                blocking_value("完成会话导入", move || {
                    session_transfer::finish_import_transfer(home, &project_path, &transfer_id)
                })
                .await
            }
            "/session/import/abort" => {
                let transfer_id = string_argument(&payload, "transferId")?;
                let home = codex_home();
                blocking_value("清理会话导入", move || {
                    session_transfer::abort_import_transfer(home, &transfer_id)?;
                    Ok(json!({"status": "ok"}))
                })
                .await
            }
            "/session/delete-messages" => {
                let (session_id, message_ids) = deletion_arguments(&payload)?;
                blocking_value("删除会话消息", move || {
                    delete_messages_persistently(codex_home(), &session_id, &message_ids)
                })
                .await
            }
            _ => json!({"status":"failed","message":format!("未知 Codey 路由：{path}")}),
        })
    }
}

pub fn make_bridge_handler(state: &Arc<AppState>) -> codey_runtime_core::bridge::BridgeHandler {
    let state_ref = Arc::clone(state);
    cdp::bridge_handler(move |path, payload| {
        let state_ref = state_ref.clone();
        async move { state_ref.bridge_request(path, payload).await }
    })
}

async fn with_session_metadata_cache<T, F>(
    state: &Arc<AppState>,
    operation: &'static str,
    task: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&mut session_metadata::SessionMetadataCache) -> T + Send + 'static,
{
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        let mut cache = match state.session_metadata_cache.try_lock() {
            Ok(cache) => cache,
            Err(std::sync::TryLockError::WouldBlock) => {
                state.session_metadata_cache_contended.notify_one();
                state
                    .session_metadata_cache
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            }
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        };
        #[cfg(not(test))]
        let mut cache = state
            .session_metadata_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        task(&mut cache)
    })
    .await
    .map_err(|error| format!("{operation}任务异常退出：{error}"))
}

pub(crate) async fn restore_default_context_budgets(state: &AppState) -> Result<(), String> {
    let _guard = state.config_write_lock.lock().await;
    let mut config = state.config.read().await.clone();
    config.model_context_by_provider.clear();
    let config = save_config_to_store(state, config).await?;
    *state.config.write().await = config;
    Ok(())
}

/// 启动或重启 Codex 失败后，征询用户并恢复默认上下文预算。
///
/// 返回 true 表示用户确认且预算已写回配置，调用方可以重新启动 Codex；
/// 返回 false 表示用户选择保留预算或对话框不可用，调用方应保留原始错误。
pub(crate) async fn recover_default_context_budgets_for_launch(
    state: &Arc<AppState>,
    reason: &str,
) -> Result<bool, String> {
    recover_default_context_budgets_with_prompt(
        state,
        crate::native_update_ui::ContextRecoveryPurpose::Launch,
        reason,
        |purpose| crate::native_update_ui::confirm_context_recovery_with_reason(purpose, reason),
    )
    .await
}

async fn recover_default_context_budgets_with_prompt<F, Fut>(
    state: &Arc<AppState>,
    purpose: crate::native_update_ui::ContextRecoveryPurpose,
    reason: &str,
    prompt: F,
) -> Result<bool, String>
where
    F: FnOnce(crate::native_update_ui::ContextRecoveryPurpose) -> Fut,
    Fut: std::future::Future<Output = Result<bool, String>>,
{
    if !state
        .config
        .read()
        .await
        .model_context_by_provider
        .values()
        .any(|models| !models.is_empty())
    {
        return Ok(false);
    }
    // 询问失败按用户未确认处理：保留自定义预算比静默丢弃更安全。
    if !prompt(purpose).await.unwrap_or(false) {
        return Ok(false);
    }
    restore_default_context_budgets(state).await?;
    error_log::record_failure(
        "context_recovery",
        "restore_default_context_budgets_for_launch",
        reason.to_string(),
        json!({ "purpose": purpose.as_str() }),
    );
    Ok(true)
}

async fn save_config_to_store(
    state: &AppState,
    config: CodeyConfig,
) -> Result<CodeyConfig, String> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || store.persist(config))
        .await
        .map_err(|error| format!("保存 Codey 配置任务异常退出：{error}"))?
        .map_err(|error| error.to_string())
}

const LOCAL_ROUTE_CONFIG_READ_ONLY_ERROR: &str =
    "本地路由已关闭，本地线路配置当前为只读；请先启用本地路由";

pub(super) fn ensure_local_route_config_writable(config: &CodeyConfig) -> Result<(), String> {
    if config.local_router_enabled {
        Ok(())
    } else {
        Err(LOCAL_ROUTE_CONFIG_READ_ONLY_ERROR.to_string())
    }
}

fn local_route_config_changed(previous: &CodeyConfig, next: &CodeyConfig) -> bool {
    previous.active_profile_id != next.active_profile_id
        || previous.profiles != next.profiles
        || previous.selected_models_by_provider != next.selected_models_by_provider
        || previous.manual_third_party_models_by_provider
            != next.manual_third_party_models_by_provider
        || previous.declared_official_models_by_provider
            != next.declared_official_models_by_provider
        || previous.upstream_models_by_provider != next.upstream_models_by_provider
        || previous.upstream_speed_tiers_by_provider != next.upstream_speed_tiers_by_provider
        || previous.model_ultrafast_by_provider != next.model_ultrafast_by_provider
        || previous.model_reasoning_efforts_by_provider != next.model_reasoning_efforts_by_provider
        || previous.model_context_by_provider != next.model_context_by_provider
        || previous.default_model != next.default_model
        || previous.initial_route_import_completed != next.initial_route_import_completed
}

fn ensure_local_route_config_change_allowed(
    previous: &CodeyConfig,
    next: &CodeyConfig,
) -> Result<(), String> {
    if previous.local_router_enabled && next.local_router_enabled {
        return Ok(());
    }
    if local_route_config_changed(previous, next) {
        return Err(LOCAL_ROUTE_CONFIG_READ_ONLY_ERROR.to_string());
    }
    Ok(())
}

pub(super) fn validate_official_account_config_change(
    previous: &CodeyConfig,
    next: &CodeyConfig,
) -> Result<(), String> {
    if previous.official_account_available_this_launch {
        return Ok(());
    }
    // 存储账号各自带着自己的凭据，本地路由可以不依赖本次启动的默认登录
    // 直接转发，因此这类线路允许出现并被启用。
    let runs_without_codex_login = |profile: &ProviderProfile| {
        next.local_router_enabled && profile.official_account_id.is_some()
    };
    if next.active_profile().is_some_and(|profile| {
        profile.enabled && profile.official_account && !runs_without_codex_login(&profile)
    }) {
        return Err(
            "本次 Codex 由 API Key 线路启动，不能启用官方账号线路；请先在线路设置中添加官方账号并设为默认，再重新启动 Codey"
                .to_string(),
        );
    }
    if next.profiles.iter().any(|profile| {
        profile.official_account
            && !runs_without_codex_login(profile)
            && !previous.profiles.iter().any(|previous_profile| {
                previous_profile.id == profile.id && previous_profile.official_account
            })
    }) {
        return Err(
            "本次 Codex 由 API Key 线路启动，不能新增官方账号线路；请先在线路设置中添加官方账号并设为默认，再重新启动 Codey"
                .to_string(),
        );
    }
    Ok(())
}

pub(super) async fn prepare_routes_for_current_launch(state: &Arc<AppState>) -> Result<(), String> {
    let home = codex_home().to_path_buf();
    let accounts = state.official_accounts();
    let probe = match state.take_official_account_probe_prewarm().await {
        Some(task) => task,
        None => {
            let home = home.clone();
            tokio::task::spawn_blocking(move || {
                crate::codex_provider::OfficialAccountLaunch::resolve(&home, &accounts)
            })
        }
    };
    let official_launch = probe
        .await
        .map_err(|error| format!("解析默认官方账号的任务异常退出：{error}"))?
        .map_err(|error| format!("解析默认官方账号失败：{error:#}"))?;

    commit_official_launch_routes(state, official_launch, home).await
}

async fn commit_official_launch_routes(
    state: &Arc<AppState>,
    official_launch: crate::codex_provider::OfficialAccountLaunch,
    home: PathBuf,
) -> Result<(), String> {
    let _config_write_guard = state.config_write_lock.lock().await;
    let previous = state.config.read().await.clone();
    let known_provider_ids = official_accounts::known_official_account_provider_ids(&previous);
    let current_accounts = state.official_accounts();
    let probe_home = home.clone();
    let (official_launch, account_provider_ids) = tokio::task::spawn_blocking(move || {
        let mut official_launch = official_launch;
        let account_provider_ids =
            official_launch.reconcile_current_accounts(&probe_home, &current_accounts)?;
        let account_provider_ids = official_accounts::include_existing_account_files(
            &current_accounts,
            account_provider_ids,
            &known_provider_ids,
        )?;
        Ok::<_, anyhow::Error>((official_launch, account_provider_ids))
    })
    .await
    .map_err(|error| format!("校验官方账号线路任务异常退出：{error}"))?
    .map_err(|error| format!("校验官方账号线路失败：{error:#}"))?;
    if !previous.local_router_enabled {
        let mut next =
            read_only_config_for_official_probe(previous.clone(), official_launch.status);
        official_accounts::prune_deleted_account_state(&mut next, &account_provider_ids);
        if persisted_config_changed(&previous, &next) {
            next.settings_revision = previous.settings_revision.saturating_add(1);
            next = save_config_to_store(state, next).await?;
        }
        *state.config.write().await = next;
        return Ok(());
    }
    let mut next = route_config_for_official_probe(&previous, official_launch)?;
    official_accounts::reconcile_official_route_changes_async(
        &previous,
        &mut next,
        &account_provider_ids,
        &home,
    )
    .await;
    // 派生时会按第三方线路占用的短名称挤开官方线路的短名称，把结果写回
    // 账号记录，账号面板显示的短名称才和线路列表、模型前缀保持一致。
    if let Err(error) =
        official_accounts::reconcile_official_account_short_names(&state.official_accounts(), &next)
            .await
    {
        error_log::record_failure(
            "official_account_short_name_reconcile_failed",
            "prepare_routes_for_current_launch",
            error,
            json!({}),
        );
    }

    if persisted_config_changed(&previous, &next) {
        if next.settings_revision == previous.settings_revision {
            next.settings_revision = previous.settings_revision.saturating_add(1);
        }
        next = models::save_config_with_route_speed_changes(state, &previous, next, &home)
            .await
            .map_err(|error| format!("保存启动线路准备结果失败：{error}"))?;
    }
    *state.config.write().await = next;
    Ok(())
}

fn read_only_config_for_official_probe(
    mut config: CodeyConfig,
    official_status: OfficialAccountProfileStatus,
) -> CodeyConfig {
    match official_status {
        OfficialAccountProfileStatus::Available(_) => {
            config.official_account_available_this_launch = true;
            config.official_account_status_this_launch = LaunchOfficialAccountStatus::Authenticated;
        }
        OfficialAccountProfileStatus::Unavailable { .. } => {
            config.official_account_available_this_launch = false;
            config.official_account_status_this_launch =
                LaunchOfficialAccountStatus::Unauthenticated;
        }
        OfficialAccountProfileStatus::Unknown { .. } => {
            config.official_account_available_this_launch = false;
            config.official_account_status_this_launch = LaunchOfficialAccountStatus::Unknown;
        }
    }
    config
}

fn route_config_for_official_probe(
    previous: &CodeyConfig,
    launch: crate::codex_provider::OfficialAccountLaunch,
) -> Result<CodeyConfig, String> {
    let crate::codex_provider::OfficialAccountLaunch {
        status: official_status,
        profiles: official_profiles,
        has_stored_accounts,
    } = launch;
    let mut next = previous.clone();
    match official_status {
        OfficialAccountProfileStatus::Available(_) => {
            next.remember_model_aliases();
            next.apply_launch_official_profiles(official_profiles);
            next.initial_route_import_completed = true;
            next = next.normalize();
            next.official_account_available_this_launch = true;
            next.official_account_status_this_launch = LaunchOfficialAccountStatus::Authenticated;
        }
        OfficialAccountProfileStatus::Unavailable { reason } => {
            next = apply_unavailable_official_probe(
                next,
                reason,
                official_profiles,
                has_stored_accounts,
            )?;
        }
        OfficialAccountProfileStatus::Unknown { reason, .. } => {
            if should_attempt_official_launch_when_auth_unknown(previous) {
                next.remember_model_aliases();
                next.apply_launch_official_profiles(official_profiles);
                next.initial_route_import_completed = true;
                next = next.normalize();
                next.official_account_available_this_launch = true;
                next.official_account_status_this_launch = LaunchOfficialAccountStatus::Unknown;
                error_log::record_failure_with_metadata(
                    "official_auth_probe_inconclusive",
                    "prepare_routes_for_current_launch",
                    reason,
                    error_log::FailureMetadata {
                        stage: Some("startup.auth_probe".to_string()),
                        recoverable: Some(true),
                    },
                    official_auth_route_diagnostics(
                        previous,
                        "unknown",
                        "launch_with_official_auth",
                    ),
                );
            } else {
                next.official_account_available_this_launch = false;
                next.official_account_status_this_launch = LaunchOfficialAccountStatus::Unknown;
                error_log::record_failure_with_metadata(
                    "official_auth_probe_inconclusive",
                    "prepare_routes_for_current_launch",
                    reason,
                    error_log::FailureMetadata {
                        stage: Some("startup.auth_probe".to_string()),
                        recoverable: Some(true),
                    },
                    official_auth_route_diagnostics(previous, "unknown", "third_party_route"),
                );
            }
        }
    }
    Ok(next)
}

fn apply_unavailable_official_probe(
    mut next: CodeyConfig,
    reason: String,
    official_profiles: Vec<ProviderProfile>,
    has_stored_accounts: bool,
) -> Result<CodeyConfig, String> {
    let has_official_route = next
        .profiles
        .iter()
        .any(|profile| profile.enabled && profile.official_account);
    // Stored accounts keep their own credentials, so their routes stay usable
    // through the local router even when the default login is unavailable.
    // 没有账号记录时派生出来的是 Codex 登录自己的兼容线路，本次登录不可用时
    // 不能把它留在配置里。
    let keeps_account_routes = official_profiles
        .iter()
        .any(|profile| profile.official_account_id.is_some());
    let fallback = if next.has_third_party_route() {
        "third_party_route"
    } else if keeps_account_routes {
        "stored_account_routes"
    } else if has_stored_accounts {
        // 账号都还在，只是凭据已失效：清掉线路，等用户重新添加账号。
        "stored_accounts_invalid"
    } else if has_official_route {
        "startup_blocked"
    } else {
        "no_official_route_configured"
    };
    let diagnostics = official_auth_route_diagnostics(&next, "unauthenticated", fallback);
    if has_official_route || keeps_account_routes {
        // A non-empty launch profile list can be the disposable route derived
        // from the current Codex login. When that login is unavailable, clear
        // the route and return to the initial-import placeholder instead of
        // asking the user to configure an account that was never stored.
        if official_profiles.is_empty()
            && !next.has_third_party_route()
            && !keeps_account_routes
            && !has_stored_accounts
        {
            let error = format!(
                "Codey 中没有设为默认的官方账号，也没有已保存的 API Key 线路；请先添加官方账号并设为默认，或添加第三方 API 线路。认证诊断：{reason}"
            );
            error_log::record_failure_with_metadata(
                "official_auth_unavailable",
                "prepare_routes_for_current_launch",
                error.clone(),
                error_log::FailureMetadata {
                    stage: Some("startup.auth_probe".to_string()),
                    recoverable: Some(true),
                },
                diagnostics,
            );
            return Err(error);
        }
        // 登录不可用时只保留存储账号的线路，其余派生线路（含已删除账号留下的
        // 记录）一并清空，避免本地路由继续暴露不可用的官方线路。
        next.remember_model_aliases();
        next.apply_launch_official_profiles(if keeps_account_routes {
            official_profiles
        } else {
            Vec::new()
        });
        next = next.normalize();
        if next.profiles.len() == 1 && next.profiles[0].is_unconfigured_default() {
            // Let the next launch import the current Codex provider instead of
            // validating the blank placeholder and exiting.
            next.initial_route_import_completed = false;
        }
    }
    error_log::record_failure_with_metadata(
        "official_auth_unavailable",
        "prepare_routes_for_current_launch",
        reason,
        error_log::FailureMetadata {
            stage: Some("startup.auth_probe".to_string()),
            recoverable: Some(true),
        },
        diagnostics,
    );
    next.official_account_available_this_launch = false;
    next.official_account_status_this_launch = LaunchOfficialAccountStatus::Unauthenticated;
    Ok(next)
}

fn official_auth_route_diagnostics(
    config: &CodeyConfig,
    probe_status: &str,
    fallback: &str,
) -> serde_json::Value {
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
    serde_json::json!({
        "probeStatus": probe_status,
        "fallback": fallback,
        "activeProfileId": active_profile.as_ref().map(|profile| profile.id.clone()),
        "activeProfileOfficial": active_profile.as_ref().map(|profile| profile.official_account),
        "profileCount": config.profiles.len(),
        "officialProfileCount": official_profile_count,
        "thirdPartyProfileCount": third_party_profile_count,
        "hasThirdPartyRoute": config.has_third_party_route(),
        "routerRequiresOpenaiAuth": config.router_requires_openai_auth(),
        "initialRouteImportCompleted": config.initial_route_import_completed,
        "officialAccountAvailableBeforeProbe": config.official_account_available_this_launch,
        "officialAccountStatusBeforeProbe": config.official_account_status_this_launch,
        "credentialsIncluded": false,
    })
}

fn should_attempt_official_launch_when_auth_unknown(config: &CodeyConfig) -> bool {
    if !config.profiles.iter().any(|profile| profile.enabled) {
        return false;
    }
    if config.looks_like_empty_default_route() {
        return true;
    }
    if config
        .active_profile()
        .is_some_and(|profile| profile.enabled && profile.official_account)
    {
        return true;
    }
    if !config.has_third_party_route() {
        return true;
    }
    let Some(default_model) = config.default_model() else {
        return false;
    };
    config.profiles.iter().any(|profile| {
        profile.enabled
            && profile.official_account
            && default_model
                .starts_with(&crate::local_router::model_alias(profile.provider_id(), ""))
    })
}

fn persisted_config_changed(previous: &CodeyConfig, next: &CodeyConfig) -> bool {
    // The two launch-only fields are the usual difference after the official
    // probe; only mask them (which needs a copy) when they actually differ.
    if previous.official_account_available_this_launch
        == next.official_account_available_this_launch
        && previous.official_account_status_this_launch == next.official_account_status_this_launch
    {
        return previous != next;
    }
    let mut previous = previous.clone();
    let mut next = next.clone();
    previous.official_account_available_this_launch = false;
    next.official_account_available_this_launch = false;
    previous.official_account_status_this_launch = LaunchOfficialAccountStatus::Unauthenticated;
    next.official_account_status_this_launch = LaunchOfficialAccountStatus::Unauthenticated;
    previous != next
}

pub async fn invoke_api(state: &Arc<AppState>, command: &str, args: Value) -> Value {
    invoke_command(state, command, args)
        .await
        .unwrap_or_else(api_error_message)
}

async fn invoke_command(
    state: &Arc<AppState>,
    command: &str,
    args: Value,
) -> Result<Value, String> {
    use crate::olem_manager::{self, Action};
    let component_result = |result: anyhow::Result<OlemStatus>| {
        result
            .map(|status| json!(status))
            .map_err(|error| format!("{error:#}"))
    };
    match command {
        "load_codey_config" => load_codey_config(state).await,
        "get_olem_status" => component_result(olem_manager::status(state).await),
        "remove_olem" => {
            // 复核到删除之间不能启动 Codex 或保存重新启用受管程序的配置。
            let _runtime_operation = state.runtime_operation.lock().await;
            let _config_write_guard = state.config_write_lock.lock().await;
            component_result(olem_manager::remove(state).await)
        }
        "unmanage_olem" => {
            let _runtime_operation = state.runtime_operation.lock().await;
            let _config_write_guard = state.config_write_lock.lock().await;
            let removal = state
                .olem
                .begin_removal()
                .map_err(|error| error.to_string())?;
            let status = current_olem_status_async(state).await;
            if status.detection_failed {
                return Err("无法确认 Codex 配置，已取消外部 Olem 纳管操作".to_string());
            }
            if !status.external_olem {
                return Err("未找到可识别的外部 Olem 配置".to_string());
            }
            let report = tokio::task::spawn_blocking(|| unmanage_olem(codex_home()))
                .await
                .map_err(|error| format!("取消外部 Olem 纳管任务异常退出：{error}"))?
                .map_err(|error| format!("取消外部 Olem 纳管失败：{error:#}"))?;
            if !report.changed() {
                return Err("外部 Olem 配置已发生变化，请重新检查后重试".to_string());
            }
            let restart_required = state.runtime.lock().await.is_some();
            if restart_required {
                removal.mark_external_config_changed();
            }
            let status = current_olem_status_async(state).await;
            Ok(json!({
                "configFiles": report.config_files,
                "hooksFiles": report.hooks_files,
                "restartRequired": restart_required,
                "status": status,
            }))
        }
        "discover_local_olem" => {
            olem_manager::local::discover(state, optional_argument(&args, "selected")?)
                .await
                .map(|v| json!(v))
                .map_err(|e| format!("{e:#}"))
        }
        "pick_local_olem" => olem_manager::local::pick(state)
            .await
            .map(|v| json!(v))
            .map_err(|e| format!("{e:#}")),
        "check_local_olem_version" => {
            olem_manager::local::check_version(state, argument(&args, "path")?)
                .await
                .map(|v| json!(v))
                .map_err(|e| format!("{e:#}"))
        }
        "verify_local_olem" => olem_manager::local::verify(state, argument(&args, "path")?)
            .await
            .map(|v| json!(v))
            .map_err(|e| format!("{e:#}")),
        "check_olem_update" => component_result(olem_manager::start(state, Action::Check).await),
        "install_olem" => {
            let version = optional_argument(&args, "version")?;
            component_result(olem_manager::start(state, Action::Install(version)).await)
        }
        "query_olem_gain" => tokio::task::spawn_blocking(|| {
            let gain = crate::codex_config::query_olem_gain(codex_home())?;
            serde_json::to_value(gain).map_err(anyhow::Error::from)
        })
        .await
        .map_err(|error| format!("Olem 收益统计任务异常退出：{error}"))?
        .map_err(|error| format!("无法读取 Olem 收益：{error:#}")),
        "open_olem_repository" => {
            open_browser_page("https://github.com/SuperGness/olem".into()).await
        }
        "save_codey_config" => {
            save_codey_config_input(state, codey_config_save_input(&args)?).await
        }
        "sync_current_provider"
        | "set_route_enabled"
        | "reorder_route_models"
        | "delete_route"
        | "fetch_route_models"
        | "save_selected_models"
        | "save_default_model"
        | "save_official_route_models" => models::invoke(state, command, &args).await,
        "runtime_status" => {
            let refresh = optional_argument(&args, "refreshInjectionStatus")?.unwrap_or(false);
            runtime_status_with_options(state, refresh).await
        }
        "open_route_request_logs" => {
            open_route_request_logs(state, args.get("theme").and_then(Value::as_str)).await
        }
        "query_route_request_logs" => {
            let query = serde_json::from_value(args)
                .map_err(|error| format!("请求日志查询参数无效：{error}"))?;
            query_route_request_logs(state, query).await
        }
        "query_route_request_log_models" => {
            let query = serde_json::from_value(args)
                .map_err(|error| format!("模型候选查询参数无效：{error}"))?;
            let backend = state.config.read().await.route_request_log.backend;
            let root = codey_runtime_core::paths::default_app_state_dir();
            tokio::task::spawn_blocking(move || {
                let page = crate::route_request_log::query_route_request_log_models(
                    &root, backend, query,
                )?;
                serde_json::to_value(page).map_err(anyhow::Error::from)
            })
            .await
            .map_err(|error| format!("查询模型候选任务异常退出：{error}"))?
            .map_err(|error| format!("查询模型候选失败：{error:#}"))
        }
        "query_route_request_log_stats" => {
            let query = serde_json::from_value(args)
                .map_err(|error| format!("请求日志统计参数无效：{error}"))?;
            query_route_request_log_stats(state, query).await
        }
        "clear_route_request_logs" => clear_route_request_logs(state).await,
        "restart_codey" => schedule_restart_codey_runtime(state).await,
        "repair_codex_config" => config_repair::repair_codex_config(state).await,
        "test_notification_channel" => {
            test_notification_channel(
                state,
                argument::<NotificationChannelConfig>(&args, "channel")?,
            )
            .await
        }
        "query_official_account_usage"
        | "query_official_account_subscription"
        | "store_official_account_usage"
        | "list_official_accounts"
        | "refresh_official_account_routes"
        | "start_official_account_login"
        | "poll_official_account_login"
        | "cancel_official_account_login"
        | "import_current_codex_login"
        | "import_official_account_credential"
        | "export_official_account_credential"
        | "set_default_official_account"
        | "remove_official_account"
        | "start_official_account_siwc"
        | "poll_official_account_siwc"
        | "cancel_official_account_siwc"
        | "remove_official_account_siwc" => official_accounts::invoke(state, command, &args).await,
        "start_wechat_claw_login" => start_wechat_claw_login(state).await,
        "poll_wechat_claw_login" => {
            poll_wechat_claw_login(state, string_argument(&args, "loginId")?).await
        }
        "optimize_prompt" => optimize_prompt_command(state, string_argument(&args, "text")?).await,
        "test_prompt_optimization" => {
            test_prompt_optimization_command(
                state,
                optional_argument::<PromptOptimizationConfig>(&args, "config")?,
            )
            .await
        }
        "fetch_prompt_optimization_models" => {
            fetch_prompt_optimization_models_command(
                state,
                optional_argument::<PromptOptimizationConfig>(&args, "config")?,
            )
            .await
        }
        "check_for_updates"
        | "get_device_machine_no"
        | "download_update"
        | "update_install_report"
        | "install_downloaded_update" => updates::invoke(state, command, &args).await,
        "plugin_marketplace_status" | "repair_plugin_marketplace" => plugins::invoke(command).await,
        "codex_extensions" => extensions::invoke(state, &args).await,
        "get_codey_plugin_host_info"
        | "validate_codey_plugin_config"
        | "list_codey_plugins"
        | "get_codey_plugin_config_file"
        | "select_codey_plugin_package"
        | "inspect_codey_plugin"
        | "install_codey_plugin"
        | "set_codey_plugin_enabled"
        | "save_codey_plugin_config_file"
        | "uninstall_codey_plugin"
        | "open_codey_plugin_directory"
        | "open_codey_plugin_logs"
        | "clear_codey_plugin_logs"
        | "invoke_codey_plugin" => native_plugins::invoke(command, &args).await,
        "scan_storage_cleanup"
        | "cancel_storage_cleanup_scan"
        | "get_storage_cleanup_scan_progress"
        | "execute_storage_cleanup"
        | "reveal_storage_cleanup_path" => storage_cleanup::invoke(state, command, &args).await,
        _ => Err(format!("未知 Codey API 命令：{command}")),
    }
}

pub async fn open_route_request_logs(
    state: &Arc<AppState>,
    theme: Option<&str>,
) -> Result<Value, String> {
    let endpoint = state
        .runtime
        .lock()
        .await
        .as_ref()
        .and_then(|runtime| runtime.local_router_endpoint())
        .ok_or_else(|| "本地路由尚未运行，无法打开请求日志".to_string())?;
    open_browser_page(endpoint.request_log_url(theme)).await
}

async fn open_browser_page(url: String) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || open_system_browser(&url))
        .await
        .map_err(|error| format!("打开系统浏览器任务异常退出：{error}"))??;
    Ok(json!({"status":"ok"}))
}

pub(super) fn open_system_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(windows)]
    let mut command = {
        let mut command = Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");

    command
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法使用系统默认浏览器打开页面：{error}"))
}

pub(super) fn open_in_file_manager(path: &Path) -> Result<(), String> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|error| format!("无法访问目录：{error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("只能打开普通目录".into());
    }

    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(windows)]
    let mut command = Command::new("explorer");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");

    command
        .arg(file_manager_path(path).as_os_str())
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("无法使用系统文件管理器打开目录：{error}"))
}

fn file_manager_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        if let Some(unc) = rest.strip_prefix(r"UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

#[cfg(test)]
mod file_manager_tests {
    use super::*;

    #[test]
    fn open_in_file_manager_rejects_files_and_missing_paths() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let error = open_in_file_manager(file.path()).unwrap_err();
        assert!(error.contains("普通目录"), "{error}");
        let missing = file.path().with_file_name("missing-codey-plugin-dir");
        let error = open_in_file_manager(&missing).unwrap_err();
        assert!(error.contains("无法访问目录"), "{error}");
    }

    #[test]
    fn file_manager_path_strips_windows_extended_prefix() {
        assert_eq!(
            file_manager_path(Path::new(r"\\?\C:\Users\kim\plugin")),
            PathBuf::from(r"C:\Users\kim\plugin")
        );
        assert_eq!(
            file_manager_path(Path::new(r"\\?\UNC\server\share\plugin")),
            PathBuf::from(r"\\server\share\plugin")
        );
        assert_eq!(
            file_manager_path(Path::new("/tmp/plugins")),
            PathBuf::from("/tmp/plugins")
        );
    }
}

pub async fn query_route_request_logs(
    state: &Arc<AppState>,
    query: RouteRequestLogQuery,
) -> Result<Value, String> {
    let backend = state.config.read().await.route_request_log.backend;
    let root = codey_runtime_core::paths::default_app_state_dir();
    let page = tokio::task::spawn_blocking(move || {
        crate::route_request_log::query_route_request_logs(&root, backend, query)
    })
    .await
    .map_err(|error| format!("请求日志查询任务异常退出：{error}"))?
    .map_err(|error| format!("查询请求日志失败：{error:#}"))?;
    serde_json::to_value(page).map_err(|error| format!("请求日志查询结果序列化失败：{error}"))
}

async fn query_route_request_log_stats(
    state: &Arc<AppState>,
    query: RouteRequestLogQuery,
) -> Result<Value, String> {
    let (backend, model_aliases) = {
        let config = state.config.read().await;
        let models = config
            .runtime_profiles()
            .flat_map(|profile| {
                config
                    .routable_profile_models(profile)
                    .into_iter()
                    .map(|model| {
                        (
                            crate::model_id::model_alias(profile.provider_id(), &model),
                            model,
                        )
                    })
            })
            .collect::<Vec<_>>();
        let aliases = crate::route_request_log::RouteRequestLogModelAliases::new(
            models.iter().cloned(),
            models.iter().map(|(_, model)| model.clone()),
            config.model_alias_history.clone(),
        );
        (config.route_request_log.backend, aliases)
    };
    let root = codey_runtime_core::paths::default_app_state_dir();
    let stats = tokio::task::spawn_blocking(move || {
        crate::route_request_log::query_route_request_log_stats_with_model_aliases(
            &root,
            backend,
            query,
            model_aliases,
        )
    })
    .await
    .map_err(|error| format!("请求日志统计任务异常退出：{error}"))?
    .map_err(|error| format!("查询请求日志统计失败：{error:#}"))?;
    let mut value =
        serde_json::to_value(stats).map_err(|error| format!("请求日志统计序列化失败：{error}"))?;
    let runtime = state.runtime.lock().await.clone();
    if let Some(runtime) = runtime {
        value["recordingHealth"] = serde_json::to_value(runtime.request_log_health().await)
            .map_err(|error| format!("请求日志状态序列化失败：{error}"))?;
    }
    Ok(value)
}

async fn clear_route_request_logs_raw(
    state: &Arc<AppState>,
    root: PathBuf,
) -> crate::route_request_log::RouteRequestLogClearResult {
    // Keep the runtime decision stable while the controller serializes the
    // writer shutdown/delete/restart sequence. This does not stop or lock the
    // request forwarding task itself.
    let _runtime_operation = state.runtime_operation.lock().await;
    let runtime = state.runtime.lock().await.clone();
    let recording_enabled = {
        let config = state.config.read().await;
        config.route_request_log.enabled
            && config.route_request_log.sample_rate_per_million > 0
            && config.local_router_enabled
    };
    let result = if let Some(runtime) = runtime
        && let Some(result) = runtime.clear_request_logs().await
    {
        result
    } else {
        match tokio::task::spawn_blocking(move || {
            crate::route_request_log::clear_route_request_log_files(&root, recording_enabled)
        })
        .await
        {
            Ok(result) => result,
            Err(error) => crate::route_request_log::RouteRequestLogClearResult::failed(
                recording_enabled,
                format!("请求日志清理任务异常退出：{error}"),
            ),
        }
    };
    if result.error.is_none() {
        crate::conversation_stats::clear_turn_cache();
    }
    result
}

pub async fn clear_route_request_logs(state: &Arc<AppState>) -> Result<Value, String> {
    let result =
        clear_route_request_logs_raw(state, codey_runtime_core::paths::default_app_state_dir())
            .await;
    serde_json::to_value(result).map_err(|error| format!("请求日志清理结果序列化失败：{error}"))
}

pub async fn load_codey_config(state: &Arc<AppState>) -> Result<Value, String> {
    let mut timings = models::ModelOperationTimings::new("load_codey_config");
    let runtime_running = state.runtime.lock().await.is_some();
    timings.mark("runtimeLockMs");
    if !runtime_running && let Err(error) = prepare_routes_for_current_launch(state).await {
        error_log::record_failure(
            "route_prepare_failed",
            "load_codey_config",
            error,
            json!({}),
        );
    }
    timings.mark("prepareRoutesMs");
    let imported = ensure_default_route_imported(state).await;
    timings.mark("routeImportMs");
    let config = if imported {
        sync_provider_models_for_launch(state, true).await
    } else {
        state.config.read().await.clone()
    };
    timings.mark("initialModelSyncMs");
    let startup_error = state.startup_error.read().await.clone();
    let provider_status = current_provider_status_async(&config).await?;
    timings.mark("providerStatusMs");
    let model_state = current_model_state_async(&config).await?;
    timings.mark("modelStateMs");
    let olem_status = current_olem_status(state);
    let public_config = redacted_config(&config);
    timings.mark("publicConfigMs");
    Ok(json!({
        "config": public_config,
        "path": state.store.path().to_string_lossy(),
        "startupError": startup_error,
        "configLoadError": state.config_load_error,
        "officialAccountAvailable": config.official_account_available_this_launch,
        "officialAccountStatus": config.official_account_status_this_launch,
        "providerStatus": provider_status,
        "modelState": model_state,
        "olemStatus": olem_status,
    }))
}

pub(super) async fn ensure_default_route_imported(state: &Arc<AppState>) -> bool {
    let config = state.config.read().await.clone();
    if !config.local_router_enabled
        || !config.needs_initial_route_import()
        || config.official_account_available_this_launch
    {
        return false;
    }
    let current_provider = match current_codex_provider_for_initial_import().await {
        Ok(provider) => provider,
        Err(error) => {
            error_log::record_failure(
                "route_import_failed",
                "ensure_default_route_imported",
                error,
                json!({}),
            );
            return false;
        }
    };
    if current_provider.official {
        return false;
    }
    match sync_current_third_party_provider_state(state).await {
        Ok(status) => {
            if !status.changed {
                let _ = mark_initial_route_import_completed(state).await;
            }
            status.changed
        }
        Err(error) => {
            error_log::record_failure(
                "route_import_failed",
                "ensure_default_route_imported",
                error,
                json!({
                    "providerId": current_provider.id,
                    "providerName": current_provider.name,
                }),
            );
            false
        }
    }
}

async fn current_codex_provider_for_initial_import()
-> Result<codex_provider::CurrentProvider, String> {
    let home = codex_home().to_path_buf();
    tokio::task::spawn_blocking(move || codex_provider::current_provider(&home))
        .await
        .map_err(|error| format!("读取当前 Codex 线路任务异常退出：{error}"))?
        .map_err(|error| format!("读取当前 Codex 线路失败：{error:#}"))
}

async fn mark_initial_route_import_completed(state: &Arc<AppState>) -> Result<bool, String> {
    let _config_write_guard = state.config_write_lock.lock().await;
    let previous = state.config.read().await.clone();
    ensure_local_route_config_writable(&previous)?;
    if previous.initial_route_import_completed {
        return Ok(false);
    }
    let mut next = previous.clone();
    next.initial_route_import_completed = true;
    next.settings_revision = previous.settings_revision.saturating_add(1);
    let next = save_config_to_store(state, next)
        .await
        .map_err(|error| format!("保存首次线路导入标记失败：{error}"))?;
    *state.config.write().await = next;
    Ok(true)
}

#[cfg(windows)]
async fn select_codex_app_directory() -> Result<Option<PathBuf>, String> {
    tokio::task::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("选择 Codex 桌面应用安装目录（支持任意磁盘）")
            .pick_folder()
    })
    .await
    .map_err(|error| format!("打开 Codex 目录选择器失败：{error}"))
}

#[cfg(windows)]
fn validate_codex_app_path(path: &str) -> Result<PathBuf, String> {
    let selected = path.trim();
    if selected.is_empty() {
        return Err("请先选择 Codex 桌面应用所在目录".to_string());
    }

    let app_dir = normalize_codex_app_path_checked(Path::new(selected))
        .and_then(|app_dir| {
            codey_runtime_core::app_paths::validate_codex_app_dir(&app_dir)?;
            Ok(app_dir)
        })
        .map_err(|error| format!("{error:#}"))?;
    let executable = build_codex_executable(&app_dir);
    if !executable.is_file() {
        return Err(format!(
            "所选目录中没有可启动的 Codex 桌面应用（未找到 {}）",
            executable.display()
        ));
    }
    Ok(app_dir)
}

#[cfg(any(windows, test))]
fn refreshed_store_codex_app_path_to_persist(
    configured_app_path: &str,
    resolved_app_dir: &Path,
) -> Option<String> {
    let configured = configured_app_path.trim();
    if configured.is_empty() {
        return None;
    }
    let configured_package =
        codey_runtime_core::app_paths::packaged_selection_full_name(Path::new(configured))?;
    let resolved_package = codey_runtime_core::app_paths::packaged_app_full_name(resolved_app_dir)?;
    if configured_package.eq_ignore_ascii_case(&resolved_package)
        && Path::new(configured).try_exists().unwrap_or(false)
    {
        return None;
    }
    let updated = resolved_app_dir.to_string_lossy().to_string();
    (updated != configured).then_some(updated)
}

#[cfg(windows)]
async fn persist_refreshed_windows_codex_app_path(
    state: &Arc<AppState>,
    expected_configured_path: &str,
    updated_app_path: String,
) {
    let _config_write_guard = state.config_write_lock.lock().await;
    let previous = state.config.read().await.clone();
    if previous.codex_app_path.trim() != expected_configured_path {
        return;
    }
    let mut next = previous;
    next.codex_app_path = updated_app_path;
    next.settings_revision = next.settings_revision.saturating_add(1);
    match save_config_to_store(state, next).await {
        Ok(saved) => {
            *state.config.write().await = saved;
        }
        Err(error) => {
            eprintln!("保存刷新后的 Windows Store Codex 应用路径失败，继续本次启动：{error}");
        }
    }
}

#[cfg(windows)]
async fn ensure_windows_codex_app_path(state: &Arc<AppState>) -> Result<(), String> {
    let configured_app_path = state.config.read().await.codex_app_path.trim().to_string();
    let configured_path =
        (!configured_app_path.is_empty()).then(|| PathBuf::from(configured_app_path.as_str()));
    let resolved = tokio::task::spawn_blocking(move || {
        // The launcher needs a startable executable, not merely a normalizable
        // path: a stale or third-party directory must be reselected here instead
        // of surfacing later as a bare spawn failure.
        resolve_validated_codex_app_dir_with_saved_checked(configured_path.as_deref(), None)
    })
    .await
    .map_err(|error| format!("检测 Codex 桌面应用目录的任务异常退出：{error}"))?;
    if let Ok(Some(app_dir)) = &resolved {
        if let Some(updated) =
            refreshed_store_codex_app_path_to_persist(&configured_app_path, app_dir)
        {
            persist_refreshed_windows_codex_app_path(state, &configured_app_path, updated).await;
        }
        return Ok(());
    }
    let diagnostic = resolved.err().map(|error| format!("{error:#}"));
    if let Some(error) = &diagnostic {
        eprintln!("定位 Codex 桌面应用失败：{error}");
    }

    let Some(selected) = select_codex_app_directory().await? else {
        let error = if configured_app_path.is_empty() {
            CODEX_APP_NOT_FOUND_ERROR
        } else {
            CODEX_APP_PATH_INVALID_ERROR
        };
        return Err(format!(
            "{}；已取消选择安装目录",
            diagnostic.as_deref().unwrap_or(error)
        ));
    };
    let app_dir = validate_codex_app_path(&selected.to_string_lossy())?;
    let _config_write_guard = state.config_write_lock.lock().await;
    let mut config = state.config.read().await.clone();
    config.codex_app_path = app_dir.to_string_lossy().to_string();
    config.settings_revision = config.settings_revision.saturating_add(1);
    let config = save_config_to_store(state, config)
        .await
        .map_err(|error| format!("保存 Codex 桌面应用目录失败：{error}"))?;
    *state.config.write().await = config;
    Ok(())
}

#[cfg(test)]
pub async fn save_codey_config(
    state: &Arc<AppState>,
    config_input: CodeyConfig,
) -> Result<Value, String> {
    save_codey_config_input(state, CodeyConfigSaveInput::complete(config_input)).await
}

struct CodeyConfigSaveInput {
    config: CodeyConfig,
    codey_update_policy_present: bool,
    olem_local_present: bool,
    model_reasoning_efforts_present: bool,
    model_context_present: bool,
    local_router_enabled_present: bool,
    route_request_log_present: bool,
    stream_max_retries_present: bool,
    stream_retry_status_codes_present: bool,
    subagent_roles_present: bool,
    subagent_model_present: bool,
    subagent_reasoning_effort_present: bool,
    misc_model_present: bool,
}

#[cfg(test)]
impl CodeyConfigSaveInput {
    fn complete(config: CodeyConfig) -> Self {
        Self {
            config,
            codey_update_policy_present: true,
            olem_local_present: true,
            model_reasoning_efforts_present: true,
            model_context_present: true,
            local_router_enabled_present: true,
            route_request_log_present: true,
            stream_max_retries_present: true,
            stream_retry_status_codes_present: true,
            subagent_roles_present: true,
            subagent_model_present: true,
            subagent_reasoning_effort_present: true,
            misc_model_present: true,
        }
    }
}

fn codey_config_save_input(args: &Value) -> Result<CodeyConfigSaveInput, String> {
    let config_value = args
        .get("config")
        .ok_or_else(|| "缺少参数：config".to_string())?;
    let fields = config_value
        .as_object()
        .ok_or_else(|| "参数 config 无效：必须是 object".to_string())?;
    let codey_update_policy_present = fields.contains_key("codeyUpdatePolicy");
    let local_router_enabled_present = fields.contains_key("localRouterEnabled");
    let model_reasoning_efforts_present = fields.contains_key("modelReasoningEffortsByProvider");
    let model_context_present = fields.contains_key("modelContextByProvider");
    let route_request_log_present = fields.contains_key("routeRequestLog");
    let stream_max_retries_present = fields.contains_key("streamMaxRetries");
    let stream_retry_status_codes_present = fields.contains_key("streamRetryStatusCodes");
    let subagent_roles_present = fields.contains_key("subagentRoles");
    let subagent_model_present = fields.contains_key("subagentModel");
    let subagent_reasoning_effort_present = fields.contains_key("subagentReasoningEffort");
    let misc_model_present = fields.contains_key("miscModel");
    let config = CodeyConfig::deserialize(config_value)
        .map_err(|error| format!("参数 config 无效：{error}"))?;
    Ok(CodeyConfigSaveInput {
        config,
        olem_local_present: fields.contains_key("olemLocal"),
        codey_update_policy_present,
        model_reasoning_efforts_present,
        model_context_present,
        local_router_enabled_present,
        route_request_log_present,
        stream_max_retries_present,
        stream_retry_status_codes_present,
        subagent_roles_present,
        subagent_model_present,
        subagent_reasoning_effort_present,
        misc_model_present,
    })
}

async fn save_codey_config_input(
    state: &Arc<AppState>,
    config_input: CodeyConfigSaveInput,
) -> Result<Value, String> {
    let saved = {
        let _config_write_guard = state.config_write_lock.lock().await;
        let mut saved = save_codey_config_locked(state, config_input).await?;
        saved.config_apply = config_apply::enqueue(state, saved.reconcile_subagent_config);
        Ok::<_, String>(saved)
    }?;
    finish_codey_config_save(state, saved).await
}

struct SavedCodeyConfig {
    config_apply: Value,
    config: CodeyConfig,
    reconcile_subagent_config: bool,
    olem_status: OlemStatus,
}

async fn save_codey_config_locked(
    state: &Arc<AppState>,
    input: CodeyConfigSaveInput,
) -> Result<SavedCodeyConfig, String> {
    let CodeyConfigSaveInput {
        config: mut config_input,
        olem_local_present,
        codey_update_policy_present,
        model_reasoning_efforts_present,
        model_context_present,
        local_router_enabled_present,
        route_request_log_present,
        stream_max_retries_present,
        stream_retry_status_codes_present,
        subagent_roles_present,
        subagent_model_present,
        subagent_reasoning_effort_present,
        misc_model_present,
    } = input;
    let previous = state.config.read().await.clone();
    if config_input.settings_revision != previous.settings_revision {
        return Err("Codey 设置已被其他操作更新，请关闭后重新打开设置页面再保存".to_string());
    }
    let mut config = previous.clone();
    config.remember_model_aliases();
    config.profiles = merge_profile_secrets(config_input.profiles, &previous)?;
    config.active_profile_id = config_input.active_profile_id;
    if model_context_present
        && config_input.model_context_by_provider != previous.model_context_by_provider
    {
        for (provider_id, policies) in &config_input.model_context_by_provider {
            let profile = config
                .profiles
                .iter()
                .find(|profile| profile.provider_id() == provider_id)
                .ok_or_else(|| format!("找不到上下文配置所属线路：{provider_id}"))?;
            let available = if profile.official_account {
                model_catalog::default_official_model_slugs()
            } else {
                config
                    .upstream_models_by_provider
                    .get(provider_id)
                    .into_iter()
                    .flatten()
                    .chain(
                        config
                            .selected_models_by_provider
                            .get(provider_id)
                            .into_iter()
                            .flatten(),
                    )
                    .chain(
                        config
                            .manual_third_party_models_by_provider
                            .get(provider_id)
                            .into_iter()
                            .flatten(),
                    )
                    .cloned()
                    .collect()
            };
            models::set_model_contexts(&mut config, provider_id, Some(policies), &available)?;
        }
        config.model_context_by_provider.retain(|provider, _| {
            config_input
                .model_context_by_provider
                .contains_key(provider)
        });
    }
    if model_reasoning_efforts_present
        && config_input.model_reasoning_efforts_by_provider
            != previous.model_reasoning_efforts_by_provider
    {
        for (provider_id, efforts) in &config_input.model_reasoning_efforts_by_provider {
            let profile = config
                .profiles
                .iter()
                .find(|profile| profile.provider_id() == provider_id)
                .ok_or_else(|| format!("找不到思考强度配置所属线路：{provider_id}"))?;
            let available = if profile.official_account {
                model_catalog::default_official_model_slugs()
            } else {
                config
                    .upstream_models_by_provider
                    .get(provider_id)
                    .into_iter()
                    .flatten()
                    .chain(
                        config
                            .selected_models_by_provider
                            .get(provider_id)
                            .into_iter()
                            .flatten(),
                    )
                    .chain(
                        config
                            .manual_third_party_models_by_provider
                            .get(provider_id)
                            .into_iter()
                            .flatten(),
                    )
                    .cloned()
                    .collect()
            };
            models::set_model_reasoning_efforts(
                &mut config,
                provider_id,
                Some(efforts),
                &available,
            )?;
        }
        config
            .model_reasoning_efforts_by_provider
            .retain(|provider_id, _| {
                config_input
                    .model_reasoning_efforts_by_provider
                    .contains_key(provider_id)
            });
    }
    if codey_update_policy_present {
        config.codey_update_policy = config_input.codey_update_policy;
    }
    if local_router_enabled_present {
        config.local_router_enabled = config_input.local_router_enabled;
    }
    if route_request_log_present {
        config.route_request_log = config_input.route_request_log;
    }
    if stream_max_retries_present {
        config.stream_max_retries = config_input.stream_max_retries;
    }
    if stream_retry_status_codes_present {
        config.stream_retry_status_codes = config_input.stream_retry_status_codes;
    }
    // Native providers can have model selections without a saved Codey route.
    // Do not prune these caches during read-only saves or router transitions.
    if previous.local_router_enabled && config.local_router_enabled {
        retain_route_scoped_config(&mut config);
    }
    ensure_local_route_config_change_allowed(&previous, &config)?;
    config_input
        .webhook
        .merge_redacted_secrets(&previous.webhook);
    config_input.webhook.validate()?;
    config.webhook = config_input.webhook;
    config_input
        .prompt_optimization
        .merge_redacted_secrets(&previous.prompt_optimization);
    config_input.prompt_optimization.validate()?;
    config.prompt_optimization = config_input.prompt_optimization;
    config.codex_app_path = config_input.codex_app_path;
    config.user_scripts = config_input.user_scripts;
    config.slim_codex_pet = config_input.slim_codex_pet;
    config.scope_guard = config_input.scope_guard;
    config.gpu_launch_mode = config_input.gpu_launch_mode;
    let codex_launch_proxy = config_input.codex_launch_proxy.trim();
    if !codex_launch_proxy.is_empty() {
        crate::config::validate_codex_launch_proxy(codex_launch_proxy)?;
    }
    config.codex_launch_proxy = codex_launch_proxy.to_string();
    let olem_status = current_olem_status(state);
    if olem_local_present {
        config.olem_local = config_input.olem_local;
    }
    config.olem_enabled = config_input.olem_enabled;
    state
        .olem
        .validate_choice(&previous, &config, &olem_status)
        .await
        .map_err(|error| format!("{error:#}"))?;
    config.subagent_optimization = config_input.subagent_optimization;
    let mut explicitly_configured_subagent_models = Vec::new();
    let default_role_supplied = subagent_roles_present
        && !config_input.subagent_roles.is_empty()
        && config_input
            .subagent_roles
            .contains_key(SUBAGENT_ROLE_DEFAULT);
    if subagent_roles_present && !config_input.subagent_roles.is_empty() {
        for (role, selection) in config_input.subagent_roles {
            if SUBAGENT_ROLE_IDS.contains(&role.as_str()) {
                let selection_changed = config.subagent_roles.get(&role).is_none_or(|previous| {
                    previous.enabled != selection.enabled
                        || !model_id::equal(&previous.model, &selection.model)
                        || !previous
                            .reasoning_effort
                            .trim()
                            .eq_ignore_ascii_case(selection.reasoning_effort.trim())
                });
                if selection_changed {
                    explicitly_configured_subagent_models.push(selection.model.clone());
                }
                config.subagent_roles.insert(role, selection);
            }
        }
    }
    if !default_role_supplied && (subagent_model_present || subagent_reasoning_effort_present) {
        let fallback_model = config.subagent_model.clone();
        let fallback_effort = config.subagent_reasoning_effort.clone();
        let default_role = config
            .subagent_roles
            .entry(SUBAGENT_ROLE_DEFAULT.to_string())
            .or_insert_with(|| {
                SubagentRoleConfig::new(fallback_model.clone(), fallback_effort.clone())
            });
        if subagent_model_present {
            default_role.model = config_input.subagent_model;
        }
        if subagent_reasoning_effort_present {
            default_role.reasoning_effort = config_input.subagent_reasoning_effort;
        }
        let default_changed = !model_id::equal(&fallback_model, &default_role.model)
            || !fallback_effort
                .trim()
                .eq_ignore_ascii_case(default_role.reasoning_effort.trim());
        if default_changed {
            explicitly_configured_subagent_models.push(default_role.model.clone());
        }
    }
    if misc_model_present {
        config.misc_model = config_input.misc_model;
    }
    config.hide_full_access_warning = config_input.hide_full_access_warning;
    config.show_account_usage_in_header = config_input.show_account_usage_in_header;
    let mut config = config.normalize();
    validate_official_account_config_change(&previous, &config)?;
    if previous.local_router_enabled && config.local_router_enabled {
        config.remember_current_provider_official_model_support(
            explicitly_configured_subagent_models,
        );
    }
    config = config.normalize();
    // The input was checked before normalization. Re-enabling can migrate
    // native model selections back into the router's legacy model maps.
    if !config.local_router_enabled {
        ensure_local_route_config_change_allowed(&previous, &config)?;
    }
    if (config.subagent_optimization
        || (previous.local_router_enabled && !config.local_router_enabled))
        && let Ok(model_state) = current_model_state_async(&config).await
    {
        reconcile_subagent_models_for_mode(&mut config, &model_state);
        config = config.normalize();
    }
    // Codex reads each registered role config_file again when spawning a child.
    // Check the Codey-owned runtime files on every save while the policy stays
    // enabled, even when the in-memory role summary did not change. Enabling or
    // disabling still requires a restart to register/unregister tools and hooks.
    let reconcile_subagent_config = should_reconcile_runtime_subagent_config(&previous, &config);
    config.settings_revision = previous.settings_revision.saturating_add(1);
    let config =
        models::save_config_with_route_speed_changes(state, &previous, config, codex_home())
            .await?;
    *state.config.write().await = config.clone();
    if previous.codey_update_policy != config.codey_update_policy {
        *state.available_update.write().await = None;
        if let Ok(mut cache) = state.update_candidate_cache.try_lock() {
            *cache = None;
        }
    }
    Ok(SavedCodeyConfig {
        config_apply: Value::Null,
        config,
        reconcile_subagent_config,
        olem_status,
    })
}

pub(crate) fn install_plugin_route_handler(state: Arc<AppState>) {
    let account_state = Arc::downgrade(&state);
    crate::codey_plugins::transport::set_account_handler(Arc::new(move |email| {
        let weak = account_state.clone();
        Box::pin(async move {
            let state = weak.upgrade().ok_or("宿主正在关闭")?;
            let store = state.official_accounts();
            let lookup_email = email.clone();
            let original = tokio::task::spawn_blocking(move || store.by_email(&lookup_email))
                .await
                .map_err(|_| "读取插件账号失败")?
                .map_err(|e| e.to_string())?;
            official_accounts::refresh_official_account_tokens(&state, &original.id).await?;
            let store = state.official_accounts();
            tokio::task::spawn_blocking(move || store.plugin_credentials(&email, &original))
                .await
                .map_err(|_| "读取插件账号失败")?
                .map_err(|error| error.to_string())
        })
    }));
    let weak_for_siwc = Arc::downgrade(&state);
    crate::official_accounts::set_siwc_invalidated_listener(Some(Arc::new(move |account_id| {
        let Some(state) = weak_for_siwc.upgrade() else {
            return;
        };
        let Some(runtime) = state.runtime_handle.clone() else {
            return;
        };
        runtime.spawn(async move {
            official_accounts::refresh_official_routes_after_invalid_account(
                &state,
                "siwc_invalidation",
                &account_id,
            )
            .await;
        });
    })));
    let weak_for_official = Arc::downgrade(&state);
    crate::official_accounts::set_official_account_invalidated_listener(Some(Arc::new(
        move |account_id| {
            let Some(state) = weak_for_official.upgrade() else {
                return;
            };
            let Some(runtime) = state.runtime_handle.clone() else {
                return;
            };
            runtime.spawn(async move {
                official_accounts::refresh_official_routes_after_invalid_account(
                    &state,
                    "router_token_refresh",
                    &account_id,
                )
                .await;
            });
        },
    )));
    let state = Arc::clone(&state);
    crate::codey_plugins::set_route_handler(Arc::new(move |plugin_id, change| {
        let (route_id, _) = apply_plugin_route_change(&state, plugin_id, change)?;
        Ok(route_id)
    }));
}

fn apply_plugin_route_change(
    state: &Arc<AppState>,
    plugin_id: &str,
    change: crate::codey_plugins::RouteChange,
) -> Result<(Option<String>, bool), String> {
    let _write_guard = state.config_write_lock.blocking_lock();
    let current = state.config.blocking_read().clone();
    let mut next = current.clone();
    let mut rebind_transport = false;
    let route_id = match change {
        crate::codey_plugins::RouteChange::ValidateUpsert {
            spec,
            create_if_missing,
        } => {
            crate::plugin_routes::upsert(&mut next, plugin_id, *spec, create_if_missing)?;
            return Ok((None, false));
        }
        crate::codey_plugins::RouteChange::Upsert {
            spec,
            create_if_missing,
            rebind_transport: rebind,
        } => {
            rebind_transport = rebind;
            crate::plugin_routes::upsert(&mut next, plugin_id, *spec, create_if_missing)?
        }
        crate::codey_plugins::RouteChange::Release => {
            crate::plugin_routes::release(&mut next, plugin_id);
            None
        }
    };
    if next == current {
        if rebind_transport {
            if let Ok(guard) = state.runtime.try_lock()
                && let Some(runtime) = guard.as_ref()
            {
                let _ = runtime.sync_local_router_routes(&current);
            }
            if state.runtime_handle.is_some() {
                config_apply::enqueue(state, false);
            }
        }
        return Ok((route_id, false));
    }
    // 与手动启停线路一致：子代理不能继续引用已消失的插件模型。
    if next.subagent_optimization
        && let Ok(model_state) = models::current_model_state(&next)
    {
        reconcile_subagent_models_for_mode(&mut next, &model_state);
        next = next.normalize();
    }
    next.settings_revision = current.settings_revision.saturating_add(1);
    let catalog_refresh =
        models::refresh_existing_catalog_for_config_change(&current, &next, codex_home())?;
    let stored = match state.store.persist(next) {
        Ok(stored) => stored,
        Err(error) => {
            return Err(models::rollback_model_catalog_after_config_save(
                catalog_refresh,
                format!("{error:#}"),
            ));
        }
    };
    *state.config.blocking_write() = stored.clone();
    if rebind_transport
        && state.runtime_handle.is_none()
        && let Ok(guard) = state.runtime.try_lock()
        && let Some(runtime) = guard.as_ref()
    {
        let _ = runtime.sync_local_router_routes(&stored);
    }
    config_apply::enqueue(state, true);
    Ok((route_id, true))
}

fn merge_profile_secrets(
    mut profiles: Vec<crate::config::ProviderProfile>,
    previous: &CodeyConfig,
) -> Result<Vec<crate::config::ProviderProfile>, String> {
    let previous_by_id = previous
        .profiles
        .iter()
        .map(|profile| (profile.id.as_str(), profile))
        .collect::<std::collections::HashMap<_, _>>();
    for profile in &mut profiles {
        // 先验证请求原值，避免历史配置归一化把拼写错误当作默认协议保存。
        profile.validate_upstream_protocol_input()?;
        let previous_profile = previous_by_id.get(profile.id.as_str()).copied();
        profile.merge_redacted_secret(previous_profile);
        if let Some(previous_profile) = previous_profile {
            let auth_mode_changed = !profile
                .auth_mode
                .trim()
                .eq_ignore_ascii_case(previous_profile.auth_mode.trim());
            if auth_mode_changed {
                profile.model_request_headers.clear();
                profile.source_provider_id = None;
                profile.supports_remote_compaction = false;
                // Official routes derive WebSocket support automatically. Do
                // not carry that derived capability into a newly converted
                // API-key route; third-party WebSocket remains explicit opt-in.
                profile.supports_websockets = false;
                profile.supports_auto_review = false;
                if profile.auth_mode.trim() == crate::config::AUTH_MODE_API_KEY {
                    profile.official_account = false;
                    profile.official_account_id = None;
                }
            } else {
                // Keep source-owned identity fields attached to the saved route
                // even though the renderer sends the whole form back. Transport
                // capabilities are user-editable route settings.
                profile.source_provider_id = previous_profile.source_provider_id.clone();
                profile.official_account = previous_profile.official_account;
                profile.official_account_id = previous_profile.official_account_id.clone();
            }
            crate::plugin_routes::retain_plugin_ownership(profile, previous_profile)?;
        } else {
            profile.plugin_owner_id = None;
            profile.plugin_route_spec = None;
        }
        if profile.short_name.trim().is_empty()
            && !profile.is_unconfigured_default()
            && !previous_profile.is_some_and(|saved| {
                saved.short_name.trim().is_empty() && saved.name.trim() == profile.name.trim()
            })
        {
            return Err("请输入短名称".to_string());
        }
        profile.normalize();
        if profile.name.chars().count() > MAX_ROUTE_NAME_CHARS {
            return Err(format!(
                "线路「{}」的线路名最多 {MAX_ROUTE_NAME_CHARS} 个字符",
                profile.name
            ));
        }
    }
    validate_provider_profiles(&profiles)?;
    Ok(profiles)
}

fn retain_route_scoped_config(config: &mut CodeyConfig) {
    let provider_ids = config
        .profiles
        .iter()
        .map(|profile| {
            profile
                .source_provider_id
                .as_deref()
                .unwrap_or(profile.id.as_str())
                .to_string()
        })
        .collect::<std::collections::HashSet<_>>();
    config
        .model_context_by_provider
        .retain(|provider_id, _| provider_ids.contains(provider_id));
    config
        .model_reasoning_efforts_by_provider
        .retain(|provider_id, _| provider_ids.contains(provider_id));
    config
        .selected_models_by_provider
        .retain(|provider_id, _| provider_ids.contains(provider_id));
    config
        .manual_third_party_models_by_provider
        .retain(|provider_id, _| provider_ids.contains(provider_id));
    config
        .declared_official_models_by_provider
        .retain(|provider_id, _| provider_ids.contains(provider_id));
    config
        .upstream_models_by_provider
        .retain(|provider_id, _| provider_ids.contains(provider_id));
    config
        .upstream_speed_tiers_by_provider
        .retain(|provider_id, _| provider_ids.contains(provider_id));
}

fn current_olem_status(state: &AppState) -> OlemStatus {
    state
        .olem
        .decorate(olem_status_or_blocked(olem_status(codex_home())))
}

async fn current_olem_status_async(state: &AppState) -> OlemStatus {
    let result = tokio::task::spawn_blocking(|| olem_status(codex_home()))
        .await
        .map_err(|_| ());
    let status = match result {
        Ok(inner) => olem_status_or_blocked(inner),
        Err(()) => OlemStatus {
            detection_failed: true,
            ..Default::default()
        },
    };
    state.olem.decorate(status)
}

fn olem_status_or_blocked<E>(status: Result<OlemStatus, E>) -> OlemStatus {
    status.unwrap_or(OlemStatus {
        detection_failed: true,
        ..Default::default()
    })
}

async fn finish_codey_config_save(
    state: &Arc<AppState>,
    saved: SavedCodeyConfig,
) -> Result<Value, String> {
    let model_state = current_model_state_async(&saved.config).await?;
    let restart_required = runtime_config_requires_restart(state, &saved.config).await;
    let provider_status = current_provider_status_async(&saved.config).await?;
    let model_hot_reload = models::ModelHotReloadOutcome {
        config_apply: Some(saved.config_apply),
        ..Default::default()
    };
    let route_request_log_hot_reload = RouteRequestLogHotReloadOutcome::default();
    let subagent_hot_reload = SubagentHotReloadOutcome::default();
    let subagent_config_hot_reloaded = false;
    let subagent_config_repaired = false;
    let subagent_config_health = subagent_hot_reload.health();
    let subagent_config_repair_reasons = subagent_hot_reload.repair_reasons();
    let subagent_config_hot_reload_error = subagent_hot_reload.error();
    let public_config = redacted_config(&saved.config);
    Ok(model_hot_reload.add_to_response(json!({
        "status":"ok",
        "config":public_config,
        "providerStatus":provider_status,
        "modelState":model_state,
        "olemStatus":saved.olem_status,
        "restartRequired":restart_required,
        "routeRequestLogHotReloaded":route_request_log_hot_reload.reloaded(),
        "routeRequestLogHealth":route_request_log_hot_reload.health(),
        "routeRequestLogHotReloadError":route_request_log_hot_reload.error(),
        "subagentConfigHotReloaded":subagent_config_hot_reloaded,
        "subagentConfigRepaired":subagent_config_repaired,
        "subagentConfigHealth":subagent_config_health,
        "subagentConfigRepairReasons":subagent_config_repair_reasons,
        "subagentConfigHotReloadError":subagent_config_hot_reload_error,
    })))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum RouteRequestLogHotReloadStatus {
    #[default]
    NotApplicable,
    Unchanged,
    Enabled,
    Disabled,
    Superseded,
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct RouteRequestLogHotReloadOutcome {
    status: RouteRequestLogHotReloadStatus,
    error: Option<String>,
}

impl RouteRequestLogHotReloadOutcome {
    fn superseded(error: impl Into<String>) -> Self {
        Self {
            status: RouteRequestLogHotReloadStatus::Superseded,
            error: Some(error.into()),
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Self {
            status: RouteRequestLogHotReloadStatus::Failed,
            error: Some(error.into()),
        }
    }

    fn reloaded(&self) -> bool {
        matches!(
            self.status,
            RouteRequestLogHotReloadStatus::Enabled | RouteRequestLogHotReloadStatus::Disabled
        )
    }

    fn health(&self) -> &'static str {
        match self.status {
            RouteRequestLogHotReloadStatus::NotApplicable => "not_applicable",
            RouteRequestLogHotReloadStatus::Unchanged => "unchanged",
            RouteRequestLogHotReloadStatus::Enabled => "enabled",
            RouteRequestLogHotReloadStatus::Disabled => "disabled",
            RouteRequestLogHotReloadStatus::Superseded => "superseded",
            RouteRequestLogHotReloadStatus::Failed => "failed",
        }
    }

    fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

async fn hot_reload_runtime_request_log_locked(
    state: &Arc<AppState>,
    config: &CodeyConfig,
) -> RouteRequestLogHotReloadOutcome {
    let desired = config.route_request_log.clone();
    let _config_commit_guard = state.config_write_lock.lock().await;
    let current_config = state.config.read().await.clone();
    if current_config.route_request_log != desired
        || current_config.local_router_enabled != config.local_router_enabled
    {
        return RouteRequestLogHotReloadOutcome::superseded(
            "Codey 设置在请求日志热更新前已被更新；已跳过过期配置",
        );
    }
    let Some(runtime) = state.runtime.lock().await.clone() else {
        return RouteRequestLogHotReloadOutcome::default();
    };
    if !runtime.applied_config.local_router_enabled || !current_config.local_router_enabled {
        return RouteRequestLogHotReloadOutcome::default();
    }
    let runtime_generation = state.runtime_generation.load(Ordering::Acquire);
    let current_runtime = state.runtime.lock().await.clone();
    let same_runtime = current_runtime
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &runtime));
    if state.is_shutting_down()
        || state.restart_in_progress.load(Ordering::Acquire)
        || runtime_generation != state.runtime_generation.load(Ordering::Acquire)
        || !same_runtime
        || state.startup_error.read().await.is_some()
    {
        return RouteRequestLogHotReloadOutcome::superseded(
            "Codex 运行时在请求日志热更新前发生变化；已跳过过期配置",
        );
    }

    drop(_config_commit_guard);
    #[cfg(test)]
    if let Some(gate) = &state.slow_apply_test.request_log {
        gate.wait().await;
    }
    let result = runtime.reconfigure_request_log(&desired).await;
    let _config_commit_guard = state.config_write_lock.lock().await;
    let latest = state.config.read().await;
    let same_runtime = state
        .runtime
        .lock()
        .await
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &runtime));
    if latest.route_request_log != desired
        || latest.local_router_enabled != config.local_router_enabled
        || !subagent_hot_reload_commit_is_current(
            state.is_shutting_down(),
            state.restart_in_progress.load(Ordering::Acquire),
            runtime_generation,
            state.runtime_generation.load(Ordering::Acquire),
            same_runtime,
            true,
            state.startup_error.read().await.is_some(),
        )
    {
        return RouteRequestLogHotReloadOutcome::superseded(
            "请求日志热更新期间配置或运行时已变化；等待最新配置应用",
        );
    }
    match result {
        Ok(Some(RouteRequestLogReconfigure::Unchanged)) => RouteRequestLogHotReloadOutcome {
            status: RouteRequestLogHotReloadStatus::Unchanged,
            error: None,
        },
        Ok(Some(RouteRequestLogReconfigure::Enabled)) => RouteRequestLogHotReloadOutcome {
            status: RouteRequestLogHotReloadStatus::Enabled,
            error: None,
        },
        Ok(Some(RouteRequestLogReconfigure::Disabled)) => RouteRequestLogHotReloadOutcome {
            status: RouteRequestLogHotReloadStatus::Disabled,
            error: None,
        },
        Ok(None) => RouteRequestLogHotReloadOutcome::default(),
        Err(error) => {
            let error = format!("请求日志热更新失败：{error:#}");
            error_log::record_failure(
                "route_request_log_hot_reload_failed",
                "reconfigure_route_request_log",
                error.clone(),
                json!({}),
            );
            RouteRequestLogHotReloadOutcome::failed(error)
        }
    }
}

fn subagent_hot_reload_commit_is_current(
    shutting_down: bool,
    restart_in_progress: bool,
    captured_generation: u64,
    current_generation: u64,
    same_runtime: bool,
    config_matches: bool,
    has_startup_error: bool,
) -> bool {
    !shutting_down
        && !restart_in_progress
        && captured_generation == current_generation
        && same_runtime
        && config_matches
        && !has_startup_error
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SubagentHotReloadStatus {
    #[default]
    NotApplicable,
    Unchanged,
    Applied,
    Repaired,
    PendingRestart,
    Superseded,
    Failed,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct SubagentHotReloadOutcome {
    status: SubagentHotReloadStatus,
    error: Option<String>,
    repair_reasons: Vec<String>,
}

impl SubagentHotReloadOutcome {
    fn pending_restart(reason: impl Into<String>) -> Self {
        Self {
            status: SubagentHotReloadStatus::PendingRestart,
            error: Some(reason.into()),
            ..Self::default()
        }
    }

    fn unchanged() -> Self {
        Self {
            status: SubagentHotReloadStatus::Unchanged,
            ..Self::default()
        }
    }

    fn applied(repaired: bool, repair_reasons: Vec<String>) -> Self {
        Self {
            status: if repaired {
                SubagentHotReloadStatus::Repaired
            } else {
                SubagentHotReloadStatus::Applied
            },
            repair_reasons,
            ..Self::default()
        }
    }

    fn superseded(error: impl Into<String>) -> Self {
        Self {
            status: SubagentHotReloadStatus::Superseded,
            error: Some(error.into()),
            ..Self::default()
        }
    }

    fn failed(error: impl Into<String>) -> Self {
        Self {
            status: SubagentHotReloadStatus::Failed,
            error: Some(error.into()),
            ..Self::default()
        }
    }

    pub(super) fn reloaded(&self) -> bool {
        matches!(
            self.status,
            SubagentHotReloadStatus::Applied | SubagentHotReloadStatus::Repaired
        )
    }

    pub(super) fn repaired(&self) -> bool {
        self.status == SubagentHotReloadStatus::Repaired
    }

    pub(super) fn requires_restart(&self) -> bool {
        self.status == SubagentHotReloadStatus::PendingRestart
    }

    pub(super) fn health(&self) -> &'static str {
        match self.status {
            SubagentHotReloadStatus::NotApplicable => "not_applicable",
            SubagentHotReloadStatus::Unchanged => "healthy",
            SubagentHotReloadStatus::Applied => "applied",
            SubagentHotReloadStatus::Repaired => "repaired",
            SubagentHotReloadStatus::PendingRestart => "pending_restart",
            SubagentHotReloadStatus::Superseded => "superseded",
            SubagentHotReloadStatus::Failed => "failed",
        }
    }

    pub(super) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(super) fn repair_reasons(&self) -> &[String] {
        &self.repair_reasons
    }
}

fn should_reconcile_runtime_subagent_config(previous: &CodeyConfig, current: &CodeyConfig) -> bool {
    previous.subagent_optimization && current.subagent_optimization
}

pub(super) async fn hot_reload_runtime_subagent_config(
    state: &Arc<AppState>,
    config: &CodeyConfig,
) -> SubagentHotReloadOutcome {
    let _runtime_operation = state.runtime_operation.lock().await;
    let outcome = hot_reload_runtime_subagent_config_locked(state, config).await;
    if outcome.status == SubagentHotReloadStatus::Superseded {
        let _commit = state.config_write_lock.lock().await;
        config_apply::enqueue(state, true);
    }
    outcome
}

async fn hot_reload_runtime_subagent_config_locked(
    state: &Arc<AppState>,
    config: &CodeyConfig,
) -> SubagentHotReloadOutcome {
    let desired_config = RuntimeSubagentConfig::from_config(config);

    // All code that needs both locks follows the lifecycle -> config order.
    // Restart already holds the lifecycle lock while launch may synchronize and
    // persist provider state, so taking the config lock first here would allow a
    // save/restart lock inversion. Release the config lock during disk work;
    // the lifecycle lock serializes deliveries and the queue follows newer saves.
    let _config_commit_guard = state.config_write_lock.lock().await;
    let current_config = state.config.read().await.clone();
    let config_matches = current_config.subagent_optimization
        && RuntimeSubagentConfig::from_config(&current_config) == desired_config
        && current_config.same_olem_runtime(config);
    if !config_matches {
        return SubagentHotReloadOutcome::superseded(
            "Codey 设置在子代理配置热更新前已被更新；已跳过过期配置",
        );
    }
    let Some(runtime) = state.runtime.lock().await.clone() else {
        return SubagentHotReloadOutcome::default();
    };
    if !runtime.supports_subagent_config_hot_reload(&current_config) {
        return SubagentHotReloadOutcome::default();
    }
    let applied_config_changed =
        runtime.applied_subagent_config().await.as_ref() != &desired_config;
    let runtime_generation = state.runtime_generation.load(Ordering::Acquire);
    let current_runtime = state.runtime.lock().await.clone();
    let same_runtime = current_runtime
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &runtime));
    let current_generation = state.runtime_generation.load(Ordering::Acquire);
    let has_startup_error = state.startup_error.read().await.is_some();
    if !subagent_hot_reload_commit_is_current(
        state.is_shutting_down(),
        state.restart_in_progress.load(Ordering::Acquire),
        runtime_generation,
        current_generation,
        same_runtime,
        config_matches,
        has_startup_error,
    ) {
        return SubagentHotReloadOutcome::superseded(
            "Codex 运行时在子代理配置热更新前发生变化；已跳过过期配置",
        );
    }

    let runtime_config = match runtime.subagent_reconcile_config(&current_config) {
        Ok(config) => config,
        Err(error) => return SubagentHotReloadOutcome::failed(format!("{error:#}")),
    };
    drop(_config_commit_guard);
    #[cfg(test)]
    let reconcile_override = state.slow_apply_test.subagents.clone();
    let result = tokio::task::spawn_blocking(move || {
        #[cfg(test)]
        if let Some(reconcile) = reconcile_override {
            return reconcile(&runtime_config);
        }
        reconcile_runtime_subagent_roles(&runtime_config)
    })
    .await
    .map_err(|error| anyhow::anyhow!("子代理运行时文件更新任务异常退出：{error}"))
    .and_then(std::convert::identity);
    match result {
        Ok(report) => {
            let _config_commit_guard = state.config_write_lock.lock().await;
            let latest_config = state.config.read().await.clone();
            let config_matches = latest_config.subagent_optimization
                && RuntimeSubagentConfig::from_config(&latest_config) == desired_config
                && latest_config.same_olem_runtime(config);
            let current_runtime = state.runtime.lock().await.clone();
            let same_runtime = current_runtime
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &runtime));
            let current_generation = state.runtime_generation.load(Ordering::Acquire);
            let has_startup_error = state.startup_error.read().await.is_some();
            if !subagent_hot_reload_commit_is_current(
                state.is_shutting_down(),
                state.restart_in_progress.load(Ordering::Acquire),
                runtime_generation,
                current_generation,
                same_runtime,
                config_matches,
                has_startup_error,
            ) {
                return SubagentHotReloadOutcome::superseded(
                    "子代理热更新期间配置或运行时已变化；等待最新配置应用",
                );
            }
            runtime.mark_subagent_config_applied(&current_config).await;
            if !report.repaired && !applied_config_changed {
                return SubagentHotReloadOutcome::unchanged();
            }
            SubagentHotReloadOutcome::applied(
                report.repaired,
                report
                    .reasons
                    .into_iter()
                    .map(|reason| reason.as_str().to_string())
                    .collect(),
            )
        }
        Err(error) => {
            if error.is::<crate::codex_config::SubagentRoleRegistrationChanged>() {
                runtime
                    .mark_subagent_config_requires_restart(&current_config)
                    .await;
                return SubagentHotReloadOutcome::pending_restart(error.to_string());
            }
            let error = format!("{error:#}");
            error_log::record_failure(
                "patch_verification_failed",
                "reconcile_subagent_runtime_files",
                error.clone(),
                json!({
                    "roleCount": config.subagent_roles.len(),
                }),
            );
            SubagentHotReloadOutcome::failed(error)
        }
    }
}

#[cfg(test)]
mod subagent_hot_reload_commit_tests;

#[cfg(test)]
mod slow_apply_tests;

fn redacted_config(config: &CodeyConfig) -> CodeyConfig {
    let mut public = config.clone();
    for profile in &mut public.profiles {
        profile.api_key_configured = !profile.api_key.trim().is_empty();
    }
    for channel in &mut public.webhook.channels {
        channel.url_configured = !channel.url.trim().is_empty();
        if !matches!(
            channel.kind,
            crate::notifications::NotificationChannelKind::Feishu
                | crate::notifications::NotificationChannelKind::Wecom
                | crate::notifications::NotificationChannelKind::Ntfy
        ) {
            channel.url.clear();
        }
        channel.bot_token_configured = !channel.bot_token.trim().is_empty();
        if channel.kind != crate::notifications::NotificationChannelKind::Telegram {
            channel.bot_token.clear();
        }
        channel.context_token_configured = !channel.context_token.trim().is_empty();
        channel.context_token.clear();
        channel.get_updates_buf.clear();
    }
    public.prompt_optimization.api_key_configured =
        !public.prompt_optimization.api_key.trim().is_empty();
    public
}

async fn account_usage_snapshot(state: &Arc<AppState>) -> Value {
    if !state.config.read().await.show_account_usage_in_header {
        return json!({"status": "disabled"});
    }
    query_official_account_usage(state, false, None).await
}

/// Reads official usage. Without an account id the header reads the default
/// account; the account list always passes an id so every stored account
/// reports its own quota.
async fn query_official_account_usage(
    state: &Arc<AppState>,
    force_refresh: bool,
    account_id: Option<String>,
) -> Value {
    if let Some(account_id) = account_id
        .map(|account_id| account_id.trim().to_string())
        .filter(|account_id| !account_id.is_empty())
    {
        // 账号列表带来的查询由用户打开「线路与模型」菜单触发，套餐跟着更新。
        return query_stored_official_account_usage(state, force_refresh, account_id, true).await;
    }
    if let Some(account_id) = header_official_account_id(state).await {
        // 页头的定时读取只刷新显示，不写回套餐：账号记录里的套餐只在打开的
        // 线路菜单里更新，后台轮询不会悄悄改账号信息。
        return query_stored_official_account_usage(state, force_refresh, account_id, false).await;
    }
    let official_proxy;
    {
        let config = state.config.read().await;
        if !official_account_available_for_usage(&config) {
            return json!({
                "status": "unavailable",
                "reason": "official_account_missing",
                "message": "当前线路列表中没有可用的官方账号线路",
            });
        }
        // 账号列表为空时额度只能来自 Codex 登录本身，出口代理取第一条官方
        // 线路，避免用另一个账号的地区查询额度。
        official_proxy = config
            .profiles
            .iter()
            .find(|profile| profile.enabled && profile.official_account)
            .map(|profile| profile.upstream_proxy.trim().to_string())
            .filter(|proxy| !proxy.is_empty());
    }

    let home = codex_home();
    let account_cache = state.account_usage_cache.cache_for_codex_home(home);
    let mut cache = account_cache.lock().await;
    account_usage::query_snapshot(&mut cache, home, force_refresh, official_proxy.as_deref()).await
}

/// 页头额度跟随设为默认的账号。没有默认账号时回落到账号列表里最早的一条，
/// 优先跳过失效账号，与失效账号不再派生线路的规则保持一致；账号全部失效时
/// 仍返回其中最早的一条，页头据此显示失效原因。
async fn header_official_account_id(state: &Arc<AppState>) -> Option<String> {
    let store = state.official_accounts();
    tokio::task::spawn_blocking(move || -> anyhow::Result<Option<String>> {
        let records = store.list()?;
        if let Some(default_id) = store.default_account_id()?
            && records.iter().any(|record| record.id == default_id)
        {
            return Ok(Some(default_id));
        }
        let fallback = records
            .iter()
            .find(|record| !record.invalid())
            .or_else(|| records.first())
            .map(|record| record.id.clone());
        Ok(fallback)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
}

/// Reads one stored account's usage from its own credential document. Tokens
/// that expired while the account was idle are refreshed first, and the egress
/// proxy of that account's route is reused so one account never queries usage
/// from two regions.
async fn query_stored_official_account_usage(
    state: &Arc<AppState>,
    force_refresh: bool,
    account_id: String,
    write_back_plan: bool,
) -> Value {
    let store = state.official_accounts();
    let home = codex_home().to_path_buf();
    let lookup_store = store.clone();
    let lookup_id = account_id.clone();
    let lookup_home = home.clone();
    let auth_path = match tokio::task::spawn_blocking(move || -> anyhow::Result<PathBuf> {
        if lookup_store.get(&lookup_id)?.is_none() {
            anyhow::bail!("找不到官方账号：{lookup_id}");
        }
        Ok(lookup_store.credential_path(&lookup_home, &lookup_id))
    })
    .await
    {
        Ok(Ok(auth_path)) => auth_path,
        Ok(Err(error)) => {
            return json!({"status": "unavailable", "reason": "official_account_missing", "message": format!("{error:#}")});
        }
        Err(error) => {
            return json!({"status": "error", "message": format!("读取官方账号任务异常退出：{error}")});
        }
    };
    let record = match official_accounts::refresh_official_account_tokens(state, &account_id).await
    {
        Ok(record) => record,
        Err(error) => {
            // 刷新令牌被官方拒绝时账号记录已经带上失效标记，这里改写成界面
            // 可识别的失效状态，卡片随即标红并触发线路重算。
            if let Some(reason) = official_account_invalid_reason(state, &account_id).await {
                return json!({
                    "status": "error",
                    "reason": "official_account_invalid",
                    "message": reason,
                });
            }
            return json!({"status": "error", "message": error});
        }
    };
    // 已确认失效的账号不再请求官方接口：既减少触发风控的无效请求，卡片也
    // 直接显示失效原因。
    if let Some(reason) = record.invalid_reason() {
        return json!({
            "status": "error",
            "reason": "official_account_invalid",
            "message": reason,
        });
    }
    let upstream_proxy = official_account_usage_proxy(state, &account_id).await;
    let snapshot = {
        let account_cache = state.account_usage_cache.cache_for_auth_path(&auth_path);
        let mut cache = account_cache.lock().await;
        account_usage::query_snapshot_at(
            &mut cache,
            &auth_path,
            force_refresh,
            upstream_proxy.as_deref(),
        )
        .await
    };
    // 官方额度接口每次都带当前的套餐类型：降级或升级之后它最先变化，账号
    // 记录跟着更新，卡片和账号列表才不会一直显示历史套餐。页头的定时读取
    // 只负责显示，不带这个参数，避免后台轮询改账号信息。
    if write_back_plan
        && snapshot.get("status").and_then(Value::as_str) == Some("ok")
        && let Some(plan_type) = snapshot.get("planType").and_then(Value::as_str)
    {
        let plan_store = store.clone();
        let plan_id = account_id.clone();
        let plan_type = plan_type.to_string();
        match tokio::task::spawn_blocking(move || {
            plan_store.update_plan_type(&plan_id, Some(&plan_type))
        })
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => error_log::record_failure(
                "official_account_plan_update_failed",
                "query_official_account_usage",
                format!("{error:#}"),
                json!({ "accountId": account_id }),
            ),
            Err(_) => {}
        }
    }
    // 令牌刚刷新过、本地仍判定有效，官方却以 401 拒绝，说明凭据已被撤销。
    // 默认账号尚未刷新的过期令牌会落在此判断之外，不会被误标。
    let credential_rejected = snapshot.get("reason").and_then(Value::as_str)
        == Some(account_usage::USAGE_REASON_CREDENTIAL_REJECTED);
    if credential_rejected && record.has_live_access_token() {
        let reason = "官方已拒绝该账号的凭据，账号可能已被停用，需要重新添加";
        if mark_official_account_invalid(state, &record, reason).await {
            return json!({
                "status": "error",
                "reason": "official_account_invalid",
                "message": reason,
            });
        }
    }
    snapshot
}

/// 读取账号当前的失效原因，供额度查询把错误改写成失效状态。
async fn official_account_invalid_reason(
    state: &Arc<AppState>,
    account_id: &str,
) -> Option<String> {
    let store = state.official_accounts();
    let id = account_id.to_string();
    tokio::task::spawn_blocking(move || {
        store
            .get(&id)
            .ok()
            .flatten()
            .and_then(|record| record.invalid_reason().map(ToString::to_string))
    })
    .await
    .ok()
    .flatten()
}

/// 把官方明确的凭据拒绝写回账号记录，让账号列表在下次读取时标识失效。
async fn mark_official_account_invalid(
    state: &Arc<AppState>,
    expected: &crate::official_accounts::OfficialAccountRecord,
    reason: &str,
) -> bool {
    let store = state.official_accounts();
    let account_id = expected.id.clone();
    let expected = expected.clone();
    let reason = reason.to_string();
    let marked = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
        let mut record = expected.clone();
        record.mark_invalid(&reason);
        store
            .update_credentials_if_current(&expected, &record)
            .map(|current| {
                current.is_some_and(|current| current.auth == expected.auth && current.invalid())
            })
    })
    .await;
    let error = match marked {
        Ok(Ok(false)) => return false,
        Ok(Ok(true)) => {
            // 失效账号的线路立刻下线，重新添加账号后由刷新流程恢复。
            official_accounts::refresh_official_routes_after_invalid_account(
                state,
                "mark_official_account_invalid",
                &account_id,
            )
            .await;
            return true;
        }
        Ok(Err(error)) => format!("{error:#}"),
        Err(error) => format!("保存官方账号失效标记任务异常退出：{error}"),
    };
    error_log::record_failure(
        "official_account_invalid_save_failed",
        "mark_official_account_invalid",
        error,
        json!({ "accountId": account_id }),
    );
    false
}

/// Egress proxy that belongs to one account's route. When the account has no
/// route yet the query falls back to a direct connection instead of borrowing
/// another account's proxy, so two accounts never share one exit by accident.
async fn official_account_usage_proxy(state: &Arc<AppState>, account_id: &str) -> Option<String> {
    let configured = |config: &CodeyConfig| -> Option<String> {
        config
            .profiles
            .iter()
            .find(|profile| {
                profile.official_account
                    && profile.official_account_id.as_deref() == Some(account_id)
            })
            .map(|profile| profile.upstream_proxy.trim().to_string())
            .filter(|proxy| !proxy.is_empty())
    };
    let config = state.config.read().await;
    configured(&config)
}

#[cfg(test)]
fn account_usage_enabled_for_config(config: &CodeyConfig) -> bool {
    config.show_account_usage_in_header && official_account_available_for_usage(config)
}

fn official_account_available_for_usage(config: &CodeyConfig) -> bool {
    if !config.local_router_enabled {
        return config.official_account_available_this_launch;
    }
    config
        .profiles
        .iter()
        .any(|profile| profile.enabled && profile.official_account)
}

#[cfg(test)]
fn config_requires_restart(applied: &CodeyConfig, current: &CodeyConfig) -> bool {
    config_requires_restart_with_route_status(
        provider_route_requires_restart(applied, current),
        applied,
        current,
    )
}

fn misc_model_change_requires_restart_with_catalog(
    applied: &CodeyConfig,
    current: &CodeyConfig,
    olem_active: bool,
    has_active_catalog: bool,
) -> bool {
    if applied
        .misc_model
        .trim()
        .eq_ignore_ascii_case(current.misc_model.trim())
    {
        return false;
    }
    let launch_had_input_relay =
        applied.local_router_enabled || olem_active || applied.misc_model_catalog_id().is_some();
    if !launch_had_input_relay {
        return true;
    }
    // 未安装自定义目录（纯内置官方目录）时，杂事模型若指向带 `/` 的第三方别名则无法免重启识别。
    !has_active_catalog
        && current
            .misc_model_catalog_id()
            .as_deref()
            .is_some_and(|model| model.contains('/'))
}

fn route_speed_change_requires_restart(_applied: &CodeyConfig, _current: &CodeyConfig) -> bool {
    // 速度档位（含既有模型与新同步模型）随运行时模型目录指针热更新生效。
    false
}

/// 仅比较当前进程无法热更新的配置；尚未送达的目录和角色配置由应用结果处理。
#[cfg(test)]
fn config_requires_restart_with_route_status(
    provider_route_restart_required: bool,
    applied: &CodeyConfig,
    current: &CodeyConfig,
) -> bool {
    config_requires_restart_with_catalog_status(
        provider_route_restart_required,
        applied,
        current,
        applied.olem_enabled,
        !applied.uses_builtin_official_model_catalog(),
    )
}

fn config_requires_restart_with_catalog_status(
    provider_route_restart_required: bool,
    applied: &CodeyConfig,
    current: &CodeyConfig,
    olem_active: bool,
    has_active_catalog: bool,
) -> bool {
    provider_route_restart_required
        || applied.codex_app_path != current.codex_app_path
        || applied.user_scripts != current.user_scripts
        || (applied.stream_max_retries != current.stream_max_retries
            && (!applied.local_router_enabled || !current.local_router_enabled))
        || applied.slim_codex_pet != current.slim_codex_pet
        || applied.gpu_launch_mode != current.gpu_launch_mode
        || applied.codex_launch_proxy != current.codex_launch_proxy
        || !applied.same_olem_runtime(current)
        || applied.subagent_optimization != current.subagent_optimization
        || applied.scope_guard != current.scope_guard
        || route_speed_change_requires_restart(applied, current)
        || misc_model_change_requires_restart_with_catalog(
            applied,
            current,
            olem_active,
            has_active_catalog,
        )
}

pub(super) fn provider_route_restart_required_for_runtime(
    applied: &CodeyConfig,
    current: &CodeyConfig,
) -> bool {
    !runtime_supports_current_routes_for_hot_reload(applied, current)
        || websocket_transport_requires_restart(applied, current)
        || native_web_search_capability_requires_restart(applied, current)
}

fn runtime_requires_restart(
    runtime: &CodeyRuntime,
    pending_subagent: Option<&RuntimeSubagentConfig>,
    current: &CodeyConfig,
) -> bool {
    runtime.context_budget_requires_restart()
        || runtime.unleased_global_context_blocks_custom_budgets(current)
        || runtime.missing_runtime_model_catalog_requires_restart(current)
        || config_requires_restart_with_catalog_status(
            provider_route_restart_required_for_runtime(&runtime.applied_config, current)
                || runtime.subagent_routes_require_restart(current),
            &runtime.applied_config,
            current,
            runtime.olem_active,
            runtime.has_active_or_launch_model_catalog(),
        )
        || (current.subagent_optimization
            && pending_subagent.is_some_and(|pending| pending.matches(current)))
}

async fn runtime_config_requires_restart(state: &Arc<AppState>, current: &CodeyConfig) -> bool {
    let runtime = state.runtime.lock().await.clone();
    let Some(runtime) = runtime else {
        return false;
    };
    let pending_subagent = runtime.subagent_restart_config().await;
    state.olem.requires_restart(current.managed_olem_enabled())
        || runtime_requires_restart(&runtime, pending_subagent.as_ref(), current)
}

#[cfg(test)]
mod restart_tests;

async fn cache_session_titles(state: &Arc<AppState>, payload: &Value) -> Result<Value, String> {
    let titles = payload
        .get("titles")
        .and_then(Value::as_array)
        .ok_or("titles 必须是数组")?;
    const MAX_TITLES: usize = 4096;
    let mut updates = HashMap::with_capacity(titles.len().min(MAX_TITLES));
    for (index, item) in titles.iter().enumerate() {
        let session_id = item
            .get("sessionId")
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_start_matches("local:").trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("titles[{index}].sessionId 必须是非空字符串"))?;
        let title = item
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("titles[{index}].title 必须是非空字符串"))?;
        updates.insert(session_id, title);
        if updates.len() > MAX_TITLES {
            return Err(format!("titles 一次最多同步 {MAX_TITLES} 个会话"));
        }
    }
    let mut cached = state.session_titles.write().await;
    if cached.len()
        + updates
            .keys()
            .filter(|id| !cached.contains_key(**id))
            .count()
        > MAX_TITLES
    {
        cached.clear();
    }
    cached.extend(
        updates
            .into_iter()
            .map(|(id, name)| (id.to_owned(), name.to_owned())),
    );
    Ok(json!({"status":"ok"}))
}

fn deletion_arguments(payload: &Value) -> Result<(String, Vec<String>), String> {
    let session_id = string_argument(payload, "sessionId")?;
    let items = payload
        .get("messageIds")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or("messageIds 必须是非空字符串数组")?;
    let ids = items
        .iter()
        .enumerate()
        .map(|(index, id)| {
            id.as_str()
                .filter(|id| !id.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("messageIds[{index}] 必须是非空字符串"))
        })
        .collect::<Result<_, _>>()?;
    Ok((session_id, ids))
}

fn argument<T: DeserializeOwned>(args: &Value, name: &str) -> Result<T, String> {
    optional_argument(args, name)?.ok_or_else(|| format!("缺少参数：{name}"))
}

fn optional_argument<T: DeserializeOwned>(args: &Value, name: &str) -> Result<Option<T>, String> {
    args.get(name)
        .map(T::deserialize)
        .transpose()
        .map_err(|error| format!("参数 {name} 无效：{error}"))
}

fn string_argument(args: &Value, name: &str) -> Result<String, String> {
    match args.get(name) {
        None | Some(Value::Null) => Err(format!("缺少参数：{name}")),
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(value.clone()),
        _ => Err(format!("参数 {name} 无效，必须是非空字符串")),
    }
}

fn api_error_message(error: impl ToString) -> Value {
    json!({"status":"failed","message":error.to_string()})
}

async fn blocking_value<T, F>(operation: &'static str, task: F) -> Value
where
    T: Serialize + Send + 'static,
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || {
        task().and_then(|result| {
            serde_json::to_value(result)
                .map_err(|error| anyhow::anyhow!("{operation}结果序列化失败：{error}"))
        })
    })
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => api_error_message(error),
        Err(error) => api_error_message(format!("{operation}任务异常退出：{error}")),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod startup_bench;
