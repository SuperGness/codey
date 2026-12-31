use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use codey_runtime_core::app_paths::resolve_codex_app_dir_with_saved_checked;
use codey_runtime_core::config_manager::ConfigManager;
use codey_runtime_core::launcher::build_codex_command;
use serde::Serialize;
use tokio::process::Child;
#[cfg(not(windows))]
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock, oneshot};

use crate::cdp;
use crate::codex_config::{
    RuntimeRouterConfigOptions, apply_runtime_router_config, codex_home,
    prepare_persistent_router_resume_shim as prepare_codex_router_resume_shim,
    repair_reserved_provider_ids,
    restore_runtime_config_for_router_mode as restore_codex_runtime_config_for_router_mode,
    user_owned_router_provider_occupies_id,
};
use crate::config::{
    CodeyConfig, GpuLaunchMode, ProviderProfile, RouteRequestLogConfig, RuntimeModelTarget,
};
use crate::error_log;
use crate::local_router::{self, LocalRouter, ROUTER_PROVIDER_ID, RuntimeRouterEndpoint};
use crate::maintenance_lock;
use crate::message_delete;
use crate::model_catalog;
use crate::model_id;
use crate::pet_slim_patch;
use crate::route_request_log::{RouteRequestLogClearResult, RouteRequestLogReconfigure};
use crate::session_index_cleanup::{self, SessionIndexCleanupReport};
use crate::subagent_policy;

mod platform;
mod process;
mod recovery;
pub(crate) mod runtime_copy;
#[cfg(any(windows, test))]
mod windows_activation;
#[cfg(any(windows, test))]
mod windows_packaged;
#[cfg(windows)]
pub(crate) use windows_packaged::resume_windows_packaged_thread;

use platform::*;
#[cfg(windows)]
pub(crate) use platform::{activate_visible_windows_codex_window, windows_process_in_session};
#[cfg(windows)]
pub(crate) use process::windows_cli_wrapper_target;
use process::{
    CodexLaunchOptions, SpawnedCodex, prepare_codex_for_launch, reap_child_after_cleanup,
    spawn_codex, spawn_codex_exit_watcher,
};
#[cfg(test)]
use process::{codex_runtime_arguments, gpu_launch_arguments};

const CDP_WATCHDOG_INTERVAL: Duration = Duration::from_secs(30);
const CDP_WATCHDOG_FAILURE_THRESHOLD: u8 = 2;
// 页面明确答复桥接失效后，确认这一判断不必再等一整轮巡检。
const CDP_WATCHDOG_UNHEALTHY_CONFIRM_INTERVAL: Duration = Duration::from_secs(5);
// 页面端点对 CDP 命令完全没有回应：页面忙碌不成立，target 很可能已被替换。
// 连续多轮无响应后重新发现 target，而不是一直当作"页面忙"等下去。
const CDP_WATCHDOG_UNRESPONSIVE_THRESHOLD: u8 = 3;
// 页面仍活着，只是桥接往返失败（例如常驻连接已死却还没报错）。
// 保守等待更久以免页面抖动就重建桥接，但必须有终点，
// 否则这类"半死"状态永远不会自愈。
const CDP_WATCHDOG_INCONCLUSIVE_LIMIT: u8 = 6;
// A completely unresponsive endpoint is a stronger signal than a busy page,
// so it must rebuild sooner.
const _: () = assert!(CDP_WATCHDOG_UNRESPONSIVE_THRESHOLD < CDP_WATCHDOG_INCONCLUSIVE_LIMIT);
// 连续发现失败只能说明端点暂时不可达；降低重试频率，保留后续自动恢复。
const CDP_WATCHDOG_ENDPOINT_LOSS_LIMIT: u8 = 3;
const CDP_WATCHDOG_ENDPOINT_RETRY_INTERVAL: Duration = Duration::from_secs(120);

/// A probe that only confirms disappearance deliberately keeps the code unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CodexExit {
    pub(crate) platform: &'static str,
    pub(crate) exit_code: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InjectionHealth {
    Healthy,
    Unhealthy,
    Inconclusive,
    /// 页面端点对探测命令没有任何回应。
    Unresponsive,
    /// 常驻桥接连接已经结束，页面内的调用再也无法送达。
    BridgeClosed,
    TargetUnavailable,
}

impl InjectionHealth {
    fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Unhealthy => "unhealthy",
            Self::Inconclusive => "inconclusive",
            Self::Unresponsive => "unresponsive",
            Self::BridgeClosed => "bridge_closed",
            Self::TargetUnavailable => "target_unavailable",
        }
    }
}

/// Each failure shape keeps its own budget. Letting one shape reset another
/// would let a bridge that alternates between failures avoid reinjection
/// forever, which is exactly how a half-dead bridge escapes every trigger.
/// Only a confirmed healthy probe clears the budgets.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct InjectionFailureCounters {
    unhealthy: u8,
    inconclusive: u8,
    unresponsive: u8,
}

impl InjectionFailureCounters {
    fn snapshot(self) -> serde_json::Value {
        serde_json::json!({
            "unhealthy": self.unhealthy,
            "inconclusive": self.inconclusive,
            "unresponsive": self.unresponsive,
        })
    }

    /// Keep every budget one step below its threshold after a failed rebuild so
    /// the next matching failure retries immediately, without turning the
    /// watchdog into a tight rebuild loop.
    fn after_failed_reinjection() -> Self {
        Self {
            unhealthy: CDP_WATCHDOG_FAILURE_THRESHOLD.saturating_sub(1),
            inconclusive: CDP_WATCHDOG_INCONCLUSIVE_LIMIT.saturating_sub(1),
            unresponsive: CDP_WATCHDOG_UNRESPONSIVE_THRESHOLD.saturating_sub(1),
        }
    }
}
pub const CODEX_APP_NOT_FOUND_ERROR: &str = "找不到 Codex 桌面应用";
pub const CODEX_APP_PATH_INVALID_ERROR: &str = "配置的 Codex App 路径无效或指向了 Codex CLI；请选择 Codex 桌面 App 的安装目录，不要选择 codex.exe 命令行程序或第三方 Codex 启动器";
const DISABLE_GPU_ARGUMENT: &str = "--disable-gpu";
const DISABLE_GPU_RASTERIZATION_ARGUMENT: &str = "--disable-gpu-rasterization";
const DISABLE_BACKGROUND_ECOQOS_ARGUMENT: &str = "--disable-features=UseEcoQoSForBackgroundProcess";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceStatus {
    pub session_status: String,
    pub session_files_fixed: usize,
    pub sqlite_rows_updated: usize,
    pub ghost_tasks_pruned: usize,
    pub performance_status: String,
    pub performance_detail: String,
    pub startup_injection_mode: String,
}

struct SessionMaintenanceSummary {
    status: String,
    files_fixed: usize,
    sqlite_rows_updated: usize,
    ghost_tasks_pruned: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RuntimeModelRoute {
    provider_id: String,
    name: String,
    enabled: bool,
    official_account: bool,
    upstream_protocol: String,
    supports_remote_compaction: bool,
    supports_websockets: bool,
    supports_native_web_search: bool,
    supports_auto_review: bool,
    official_siwc: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeModelConfig {
    routes: Vec<RuntimeModelRoute>,
    selected_models_by_provider: std::collections::BTreeMap<String, Vec<String>>,
    model_reasoning_efforts_by_provider: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, Vec<crate::config::ModelReasoningEffort>>,
    >,
    model_context_by_provider: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, crate::config::ModelContextConfig>,
    >,
    plugin_model_contexts: std::collections::BTreeMap<String, crate::config::ModelContextConfig>,
    manual_third_party_models_by_provider: std::collections::BTreeMap<String, Vec<String>>,
    declared_official_models_by_provider: std::collections::BTreeMap<String, Vec<String>>,
    upstream_models_by_provider: std::collections::BTreeMap<String, Vec<String>>,
    upstream_speed_tiers_by_provider: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, model_catalog::ModelSpeedTiers>,
    >,
    model_ultrafast_by_provider:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, bool>>,
    default_model: String,
    stream_max_retries: u32,
}

impl RuntimeModelConfig {
    /// 比较热更新后的配置是否完整送达，避免克隆模型映射。
    pub fn matches(&self, config: &CodeyConfig) -> bool {
        self.routes.len() == config.profiles.len()
            && self
                .routes
                .iter()
                .zip(&config.profiles)
                .all(|(route, profile)| {
                    route.provider_id == profile.provider_id()
                        && route.name == profile.name
                        && route.enabled == profile.enabled
                        && route.official_account == profile.official_account
                        && route.upstream_protocol == profile.upstream_protocol
                        && route.supports_remote_compaction == profile.supports_remote_compaction
                        && route.supports_websockets == profile.supports_websockets
                        && route.supports_native_web_search == profile.supports_native_web_search
                        && route.supports_auto_review == profile.supports_auto_review
                        && route.official_siwc == profile.official_siwc
                })
            && self.selected_models_by_provider == config.selected_models_by_provider
            && self.model_context_by_provider == config.model_context_by_provider
            && self.plugin_model_contexts == config.runtime_plugin_model_contexts()
            && self.model_reasoning_efforts_by_provider
                == config.model_reasoning_efforts_by_provider
            && self.manual_third_party_models_by_provider
                == config.manual_third_party_models_by_provider
            && self.declared_official_models_by_provider
                == config.declared_official_models_by_provider
            && self.upstream_models_by_provider == config.upstream_models_by_provider
            && self.upstream_speed_tiers_by_provider == config.upstream_speed_tiers_by_provider
            && self.model_ultrafast_by_provider == config.model_ultrafast_by_provider
            && self.default_model == config.default_model
            && self.stream_max_retries == config.stream_max_retries
    }

    pub fn from_config(config: &CodeyConfig) -> Self {
        Self {
            routes: config
                .profiles
                .iter()
                .map(|profile| RuntimeModelRoute {
                    provider_id: profile.provider_id().to_owned(),
                    name: profile.name.clone(),
                    enabled: profile.enabled,
                    official_account: profile.official_account,
                    upstream_protocol: profile.upstream_protocol.clone(),
                    supports_remote_compaction: profile.supports_remote_compaction,
                    supports_websockets: profile.supports_websockets,
                    supports_native_web_search: profile.supports_native_web_search,
                    supports_auto_review: profile.supports_auto_review,
                    official_siwc: profile.official_siwc,
                })
                .collect(),
            selected_models_by_provider: config.selected_models_by_provider.clone(),
            model_context_by_provider: config.model_context_by_provider.clone(),
            plugin_model_contexts: config.runtime_plugin_model_contexts(),
            model_reasoning_efforts_by_provider: config.model_reasoning_efforts_by_provider.clone(),
            manual_third_party_models_by_provider: config
                .manual_third_party_models_by_provider
                .clone(),
            declared_official_models_by_provider: config
                .declared_official_models_by_provider
                .clone(),
            upstream_models_by_provider: config.upstream_models_by_provider.clone(),
            upstream_speed_tiers_by_provider: config.upstream_speed_tiers_by_provider.clone(),
            model_ultrafast_by_provider: config.model_ultrafast_by_provider.clone(),
            default_model: config.default_model.clone(),
            stream_max_retries: config.stream_max_retries,
        }
    }
}

struct AppliedModelConfig {
    catalog: CodeyConfig,
    snapshot: Arc<RuntimeModelConfig>,
}

impl AppliedModelConfig {
    fn new(config: CodeyConfig) -> Self {
        let snapshot = Arc::new(RuntimeModelConfig::from_config(&config));
        Self {
            catalog: config,
            snapshot,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeSubagentConfig {
    model: String,
    reasoning_effort: String,
    roles: std::collections::BTreeMap<String, crate::config::SubagentRoleConfig>,
}

impl RuntimeSubagentConfig {
    pub fn matches(&self, config: &CodeyConfig) -> bool {
        self.model == config.subagent_model
            && self.reasoning_effort == config.subagent_reasoning_effort
            && self.roles == config.subagent_roles
    }

    pub fn from_config(config: &CodeyConfig) -> Self {
        Self {
            model: config.subagent_model.clone(),
            reasoning_effort: config.subagent_reasoning_effort.clone(),
            roles: config.subagent_roles.clone(),
        }
    }
}

pub(crate) struct ActiveRuntimeModelCatalogSwap {
    previous_pointer: crate::codex_startup_patch::RuntimeModelCatalogPointer,
    previous_active_json: Option<Option<Vec<u8>>>,
}

pub struct CodeyRuntime {
    pub codex_app_path: PathBuf,
    pub maintenance: MaintenanceStatus,
    pub applied_config: CodeyConfig,
    /// 本次实际注册了 Codey 管理的 Olem，遇到外部配置或程序缺失时跳过。
    pub(crate) olem_active: bool,
    pub(crate) olem_startup_error: Option<String>,
    context_budgets: model_catalog::RuntimeContextBudgets,
    global_context_budget: crate::codex_config::GlobalContextBudget,
    context_budget_lease_active: bool,
    startup_used_codey_catalog: bool,
    has_active_model_catalog: AtomicBool,
    active_model_catalog_pointer: Mutex<crate::codex_startup_patch::RuntimeModelCatalogPointer>,
    runtime_catalog_sync_enabled: bool,
    #[cfg(test)]
    runtime_catalog_test_paths: Option<(PathBuf, PathBuf, PathBuf)>,
    context_budget_restart_required: AtomicBool,
    applied_model_config: RwLock<AppliedModelConfig>,
    applied_subagent_config: RwLock<Arc<RuntimeSubagentConfig>>,
    subagent_restart_config: RwLock<Option<RuntimeSubagentConfig>>,
    subagent_route_catalog_installed: bool,
    pub injection_statuses: Arc<RwLock<Arc<[cdp::InjectionScriptStatus]>>>,
    injection_scripts: cdp::PreparedInjectionScripts,
    injection_websocket_url: Arc<RwLock<Arc<str>>>,
    child: Arc<Mutex<Option<Child>>>,
    process_id: Option<u32>,
    #[cfg(windows)]
    tracked_process_id: Option<Arc<std::sync::atomic::AtomicU32>>,
    #[cfg(unix)]
    unix_processes: UnixCodexProcesses,
    watchdog_shutdown: Mutex<Option<oneshot::Sender<()>>>,
    watchdog_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    exit_watchdog_shutdown: Mutex<Option<oneshot::Sender<()>>>,
    exit_watchdog_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// 运行中 Codex 会话启动时持有的官方账号；会话内的官方额度快照一直按
    /// 这个账号刷新，即使默认账号随后被切换。
    session_official_account_id: Mutex<Option<String>>,
    local_router: Option<LocalRouter>,
}

fn validate_router_provider(home: &std::path::Path) -> Result<()> {
    let config_path = home.join("config.toml");
    let snapshot = ConfigManager::new(&config_path)
        .load()
        .context("读取 Codex 持久配置失败")?;
    let document = snapshot.document();
    if user_owned_router_provider_occupies_id(document) {
        // Validate before startup maintenance. Codey-owned resume shims are
        // compatible with the live loopback table installed later.
        anyhow::bail!(
            "Codex config.toml 已占用 Codey 内部 Provider ID「{}」；请先重命名该自定义 Provider",
            crate::local_router::ROUTER_PROVIDER_ID
        );
    }
    Ok(())
}

async fn validate_startup_router_provider(home: &std::path::Path) -> Result<()> {
    let provider_home = home.to_path_buf();
    tokio::task::spawn_blocking(move || validate_router_provider(&provider_home))
        .await
        .map_err(|error| {
            let error = anyhow::Error::new(error).context("校验启动 Provider 配置任务异常退出");
            error_log::record_failure(
                "patch_failed",
                "validate_router_provider",
                format!("{error:#}"),
                serde_json::json!({
                    "codexHome": home,
                    "taskJoinFailed": true,
                }),
            );
            error
        })?
        .map_err(|error| {
            error_log::record_failure(
                "patch_failed",
                "validate_router_provider",
                format!("{error:#}"),
                serde_json::json!({
                    "codexHome": home,
                }),
            );
            error
        })
}

/// Codex 内置 `openai` 等 Provider，同名的自定义表会让它直接拒绝加载配置并
/// 退出。第三方中转教程常把自定义端点写成 `[model_providers.openai]`，所以
/// 启动前先改名；修复本身失败只记录诊断信息，不影响启动流程。
async fn repair_startup_reserved_providers(home: &std::path::Path) {
    let provider_home = home.to_path_buf();
    let result =
        tokio::task::spawn_blocking(move || repair_reserved_provider_ids(&provider_home)).await;
    let renames = match result {
        Ok(Ok(renames)) => renames,
        Ok(Err(error)) => {
            record_reserved_provider_repair_failure(home, format!("{error:#}"), false);
            return;
        }
        Err(error) => {
            record_reserved_provider_repair_failure(home, format!("{error}"), true);
            return;
        }
    };
    if renames.is_empty() {
        return;
    }
    let summary = renames
        .iter()
        .map(|rename| format!("{} -> {}", rename.from, rename.to))
        .collect::<Vec<_>>()
        .join("; ");
    error_log::record_failure_with_metadata(
        "config_repaired",
        "repair_reserved_provider_ids",
        format!("已将占用内置 Provider ID 的自定义配置改名：{summary}"),
        error_log::FailureMetadata {
            stage: Some("startup.config_repair".to_string()),
            recoverable: Some(true),
        },
        serde_json::json!({
            "codexHome": home,
            "renames": renames
                .iter()
                .map(|rename| serde_json::json!({
                    "from": rename.from,
                    "to": rename.to,
                }))
                .collect::<Vec<_>>(),
        }),
    );
}

fn record_reserved_provider_repair_failure(
    home: &std::path::Path,
    error: String,
    task_join_failed: bool,
) {
    error_log::record_failure_with_metadata(
        "patch_failed",
        "repair_reserved_provider_ids",
        error,
        error_log::FailureMetadata {
            stage: Some("startup.config_repair".to_string()),
            recoverable: Some(true),
        },
        serde_json::json!({
            "codexHome": home,
            "taskJoinFailed": task_join_failed,
        }),
    );
}

async fn run_startup_session_maintenance(
    home: &std::path::Path,
) -> Result<SessionMaintenanceSummary> {
    let maintenance_home = home.to_path_buf();
    let maintenance_result = tokio::task::spawn_blocking(move || {
        let stale_lock_recovery = maintenance_lock::recover_stale_locks(&maintenance_home);
        // A loaded Codex thread may have flushed a deleted turn after the live
        // request completed. Reapply durable tombstones after the old process
        // is stopped and before the new process can hydrate that stale data.
        let message_delete_replay = message_delete::reapply_persisted_deletions(&maintenance_home);
        // `session_index.jsonl` is also cleaned before spawn, while its
        // source snapshot is stable. The original file is backed up.
        let index_cleanup = session_index_cleanup::cleanup(&maintenance_home);
        (stale_lock_recovery, message_delete_replay, index_cleanup)
    })
    .await;
    let (stale_lock_recovery, message_delete_replay, index_cleanup) = match maintenance_result {
        Ok(result) => result,
        Err(error) => {
            let error = anyhow::Error::new(error).context("启动前会话修复任务异常退出");
            error_log::record_failure(
                "patch_failed",
                "run_startup_session_repairs",
                format!("{error:#}"),
                serde_json::json!({
                    "codexHome": home,
                }),
            );
            return Err(error);
        }
    };
    match stale_lock_recovery {
        Ok(recovered) => {
            for path in recovered {
                eprintln!("已清理陈旧维护锁：{}", path.display());
            }
        }
        Err(error) => {
            error_log::record_failure(
                "patch_failed",
                "recover_stale_maintenance_locks",
                format!("{error:#}"),
                serde_json::json!({
                    "codexHome": home,
                }),
            );
            eprintln!("清理陈旧维护锁失败：{error:#}");
        }
    }
    match message_delete_replay {
        Ok(summary) => {
            if summary.deleted > 0 {
                eprintln!(
                    "启动前重新清理了 {} 个已删除对话轮（{} 个会话）",
                    summary.deleted, summary.cleared_sessions
                );
            }
            // 失败日志按错误文本去重，不看上下文；同一错误的会话必须合并成一条，
            // 否则同一次启动里第二个及之后的会话会被静默吞掉。
            let mut failures = std::collections::BTreeMap::<String, Vec<String>>::new();
            for (session_id, message) in summary.failures {
                failures.entry(message).or_default().push(session_id);
            }
            for (message, session_ids) in failures {
                error_log::record_failure(
                    "patch_failed",
                    "reapply_message_deletion",
                    message,
                    serde_json::json!({
                        "sessionIds": session_ids,
                    }),
                );
            }
        }
        Err(error) => {
            error_log::record_failure(
                "patch_failed",
                "reapply_message_deletions",
                format!("{error:#}"),
                serde_json::json!({
                    "codexHome": home,
                }),
            );
            eprintln!("启动前重施消息删除失败：{error:#}");
        }
    }
    if let Err(error) = &index_cleanup {
        error_log::record_failure(
            "patch_failed",
            "cleanup_session_index",
            format!("{error:#}"),
            serde_json::json!({
                "codexHome": home,
            }),
        );
    }
    Ok(session_maintenance_summary(&index_cleanup))
}

async fn resolve_configured_codex_app_dir(config: &CodeyConfig) -> Result<PathBuf> {
    let configured_app_path = config.codex_app_path.trim();
    let configured_app_path_is_empty = configured_app_path.is_empty();
    let configured_app_path =
        (!configured_app_path_is_empty).then(|| PathBuf::from(configured_app_path));
    tokio::task::spawn_blocking(move || {
        let app_dir =
            resolve_codex_app_dir_with_saved_checked(configured_app_path.as_deref(), None)
                .map_err(|error| {
                    // Surface the configured-path failure in the same wording the
                    // settings page shows, while keeping the underlying diagnostic as
                    // context for logs and stderr.
                    if configured_app_path_is_empty {
                        error
                    } else {
                        error.context(CODEX_APP_PATH_INVALID_ERROR)
                    }
                })?;
        if let Some(app_dir) = app_dir.as_deref() {
            error_log::refresh_codex_app_version(Some(app_dir), None);
        }
        let app_dir = app_dir
            .map(|path| -> Result<PathBuf> {
                codey_runtime_core::app_paths::validate_codex_app_dir(&path)?;
                Ok(path)
            })
            .transpose()?;
        Ok::<_, anyhow::Error>(app_dir)
    })
    .await
    .map_err(|error| anyhow::Error::new(error).context("定位 Codex App 任务异常退出"))??
    .ok_or_else(|| {
        if configured_app_path_is_empty {
            anyhow::anyhow!("{CODEX_APP_NOT_FOUND_ERROR}；若安装了多个版本，请明确选择安装路径")
        } else {
            anyhow::anyhow!(CODEX_APP_PATH_INVALID_ERROR)
        }
    })
}

struct StartupModelCatalog {
    use_official_catalog: bool,
    model_state: model_catalog::ModelSelectionState,
}

struct PreparedProviderState {
    olem_active: bool,
    olem_startup_error: Option<String>,
    runtime_config: CodeyConfig,
    runtime_config_overrides: Vec<String>,
    context_budgets: model_catalog::RuntimeContextBudgets,
    startup_model_catalog_path: Option<PathBuf>,
    startup_used_codey_catalog: bool,
    global_context_budget: crate::codex_config::GlobalContextBudget,
    context_budget_lease_active: bool,
}

fn route_subagent_model(
    route_provider: &str,
    model: &str,
    targets: &[RuntimeModelTarget],
    config: &CodeyConfig,
) -> String {
    let requested = model.trim();
    let target = targets
        .iter()
        .find(|target| model_id::equal(&target.alias, requested))
        .or_else(|| {
            let mut matches = targets
                .iter()
                .filter(|target| model_id::equal(&target.upstream_model, requested));
            let target = matches.next()?;
            matches.next().is_none().then_some(target)
        })
        .or_else(|| {
            targets.iter().find(|target| {
                target.provider_id == route_provider
                    && model_id::equal(&target.upstream_model, requested)
            })
        });
    if let Some(target) = target {
        return config.runtime_catalog_id_for_target(target);
    }
    let official_route = targets
        .iter()
        .any(|target| target.official && target.provider_id == route_provider);
    if config.uses_builtin_official_model_catalog() || official_route {
        requested.to_string()
    } else {
        local_router::model_alias(route_provider, requested)
    }
}

fn should_install_codey_model_catalog(
    official_only: bool,
    catalog_available: bool,
    needs_route_metadata: bool,
) -> bool {
    (!official_only || needs_route_metadata) && catalog_available
}

fn router_subagent_runtime_config(
    config: &CodeyConfig,
    route_catalog_installed: bool,
) -> Result<CodeyConfig> {
    let mut runtime = config.clone();
    if !config.subagent_optimization {
        return Ok(runtime);
    }
    let targets = config.runtime_model_targets();
    let provider = config.current_provider_id().unwrap_or_default();
    for (role, selection) in &mut runtime.subagent_roles {
        if !selection.enabled {
            continue;
        }
        let routed = route_subagent_model(provider, &selection.model, &targets, config);
        selection.model = if route_catalog_installed {
            routed
        } else {
            let model = targets
                .iter()
                .find(|target| model_id::equal(&target.alias, &routed))
                .map(|target| target.upstream_model.clone())
                .unwrap_or_else(|| crate::commands::native_upstream_model(config, &routed));
            // Without a custom catalog Codex validates native slugs before the
            // router sees the request. Only strip a route when raw-id routing
            // is unambiguous, including inherited thread route metadata.
            let mut matching = targets
                .iter()
                .filter(|target| model_id::equal(&target.upstream_model, &model));
            let unique_target = match (matching.next(), matching.next()) {
                (Some(target), None) => Some(target),
                _ => None,
            };
            let preserves_route = unique_target.is_some_and(|target| {
                targets
                    .iter()
                    .find(|candidate| model_id::equal(&candidate.alias, &model))
                    .is_none_or(|alias_target| {
                        alias_target.route_id == target.route_id
                            && model_id::equal(&alias_target.upstream_model, &target.upstream_model)
                    })
            });
            anyhow::ensure!(
                preserves_route,
                "子代理角色 {role} 的模型 {routed} 无法在内置模型目录模式下安全派发：模型线路不存在、存在同名线路或标识与其他线路冲突；请补齐 Codex 模型缓存并重启，或只启用一条提供该模型的线路"
            );
            // 路由是否唯一与模型品牌无关。Codey 的官方展示名单不能
            // 代表当前 Codex 或自定义 Provider 实际支持的模型范围。
            model
        };
    }
    if let Some(default) = runtime
        .subagent_roles
        .get(crate::config::SUBAGENT_ROLE_DEFAULT)
    {
        runtime.subagent_model.clone_from(&default.model);
    }
    Ok(runtime)
}

fn validated_router_subagent_runtime_config(
    config: &CodeyConfig,
    route_catalog_installed: bool,
    home: &std::path::Path,
) -> Result<CodeyConfig> {
    if !config.subagent_optimization {
        return Ok(config.clone());
    }
    let catalog_path = crate::codex_config::runtime_model_catalog_path(
        home,
        route_catalog_installed,
        Some(&config.runtime_enabled_model_contexts()),
        &crate::codex_config::runtime_required_catalog_models(
            config,
            home,
            route_catalog_installed,
        ),
    )?;
    let runtime = router_subagent_runtime_config(config, catalog_path.is_some())?;
    if let Some(path) = catalog_path {
        model_catalog::validate_runtime_subagent_models(&path, &runtime.subagent_roles)?;
    }
    Ok(runtime)
}

fn runtime_default_model(
    config: &CodeyConfig,
    codey_catalog_installed: bool,
    model_state: &model_catalog::ModelSelectionState,
) -> Option<String> {
    let model = if codey_catalog_installed {
        config
            .effective_runtime_default_target()
            .map(|target| config.runtime_catalog_id_for_target(&target))
            .or_else(|| {
                config
                    .profiles
                    .iter()
                    .any(|profile| profile.enabled)
                    .then(|| config.default_model().map(str::to_string))
                    .flatten()
            })
            .unwrap_or_else(|| model_state.default_model.clone())
    } else {
        // The built-in Codex catalog only contains native OpenAI model ids.
        model_state.default_model.clone()
    };
    let model = model.trim();
    (!model.is_empty()).then(|| model.to_string())
}

async fn prepare_startup_model_catalog(
    config: &CodeyConfig,
    current_profile: &ProviderProfile,
    home: &std::path::Path,
    codex_app_dir: &std::path::Path,
) -> Result<StartupModelCatalog> {
    let catalog_home = home.to_path_buf();
    // The snapshot has to come from the install this launch uses, so the
    // resolved app directory is forwarded instead of re-probing the default.
    #[cfg(windows)]
    let catalog_codex_app_path =
        codey_runtime_core::app_paths::build_codex_executable(codex_app_dir)
            .to_string_lossy()
            .into_owned();
    #[cfg(not(windows))]
    let catalog_codex_app_path = codex_app_dir.to_string_lossy().into_owned();
    let use_builtin_official_catalog =
        current_profile.enabled && config.uses_builtin_official_model_catalog();
    let official_provider = use_builtin_official_catalog
        && current_profile.official_account
        && config.official_account_available_this_launch;
    let (runtime_upstream_models, runtime_selected_models) = config.runtime_catalog_models();
    let runtime_websocket_models = config.runtime_websocket_model_aliases();
    let runtime_remote_compaction_models = config.runtime_remote_compaction_model_aliases();
    let runtime_native_web_search_models = config.runtime_native_web_search_model_aliases();
    let runtime_image_detail_original_models = config.runtime_image_detail_original_model_aliases();
    let runtime_model_reasoning_efforts = config.runtime_model_reasoning_efforts();
    let mut runtime_speed_tiers = config.runtime_model_speed_tiers();
    let runtime_model_contexts = config.runtime_model_contexts();
    let runtime_plugin_model_contexts = config.runtime_plugin_model_contexts();
    let runtime_display_names = config.runtime_catalog_display_names();
    let plugin_context = !runtime_plugin_model_contexts.is_empty();
    let custom_context = !runtime_model_contexts.is_empty();
    let refresh_official_provider =
        config.official_account_available_this_launch && use_builtin_official_catalog;
    let refresh_upstream_models =
        (!use_builtin_official_catalog).then_some(runtime_upstream_models);
    let current_provider_id = current_profile.provider_id();
    let upstream_models = current_profile
        .enabled
        .then(|| {
            config
                .upstream_models_by_provider
                .get(current_provider_id)
                .cloned()
        })
        .flatten();
    let selected_models = if !current_profile.enabled {
        Vec::new()
    } else if official_provider {
        config
            .selected_models_by_provider
            .get(current_provider_id)
            .cloned()
            .unwrap_or_default()
    } else {
        config.enabled_route_models(current_provider_id)
    };
    let manual_models = current_profile
        .enabled
        .then(|| {
            config
                .manual_third_party_models_by_provider
                .get(current_provider_id)
                .cloned()
        })
        .flatten()
        .unwrap_or_default();
    let requested_default_model = current_profile
        .enabled
        .then(|| config.default_model_for_profile(current_profile))
        .flatten();
    let (refresh_result, cached_catalog_result, selection_result, has_official_context_default) =
        tokio::task::spawn_blocking(move || {
            let refresh = model_catalog::refresh_for_provider_with_contexts(
                &catalog_home,
                refresh_official_provider,
                refresh_upstream_models.as_deref(),
                &runtime_selected_models,
                model_catalog::CapabilityLists {
                    websocket_models: Some(&runtime_websocket_models),
                    native_web_search_models: Some(&runtime_native_web_search_models),
                    image_detail_original_models: Some(&runtime_image_detail_original_models),
                    remote_compaction_models: Some(&runtime_remote_compaction_models),
                },
                model_catalog::CatalogOverrides {
                    plugin_contexts: &runtime_plugin_model_contexts,
                    contexts: &runtime_model_contexts,
                    reasoning_efforts: &runtime_model_reasoning_efforts,
                    display_names: &runtime_display_names,
                    speed_tiers: Some(&runtime_speed_tiers),
                },
                &catalog_codex_app_path,
            );
            let cached_catalog = if refresh.is_err() {
                model_catalog::prepare_cached_catalog_for_current_capabilities(
                    &catalog_home,
                    &runtime_native_web_search_models,
                    &runtime_image_detail_original_models,
                    &runtime_remote_compaction_models,
                    &catalog_codex_app_path,
                )
                .and_then(|available| {
                    if available {
                        model_catalog::resolve_native_speed_declarations(
                            &catalog_home,
                            &model_catalog::CatalogContext::new(&catalog_codex_app_path),
                            &mut runtime_speed_tiers,
                        );
                        model_catalog::apply_catalog_overrides(
                            &catalog_home,
                            model_catalog::CatalogOverrides {
                                plugin_contexts: &runtime_plugin_model_contexts,
                                contexts: &runtime_model_contexts,
                                reasoning_efforts: &runtime_model_reasoning_efforts,
                                display_names: &runtime_display_names,
                                speed_tiers: Some(&runtime_speed_tiers),
                            },
                        )?;
                    }
                    Ok(available)
                })
            } else {
                Ok(false)
            };
            let selection = model_catalog::selection_state_with_manual_models(
                &catalog_home,
                official_provider,
                upstream_models.as_deref(),
                &selected_models,
                &manual_models,
                Some(&runtime_model_reasoning_efforts),
                requested_default_model.as_deref(),
                &catalog_codex_app_path,
            );
            let has_official_context_default = use_builtin_official_catalog
                && model_catalog::catalog_has_official_context_default(&catalog_home);
            (
                refresh,
                cached_catalog,
                selection,
                has_official_context_default,
            )
        })
        .await
        .map_err(|error| {
            let error = anyhow::Error::new(error).context("准备模型目录任务异常退出");
            error_log::record_failure(
                "patch_failed",
                "prepare_model_catalog",
                format!("{error:#}"),
                serde_json::json!({
                    "officialProvider": official_provider,
                    "taskJoinFailed": true,
                }),
            );
            error
        })?;

    let catalog_available = match cached_catalog_result {
        Ok(available) => available,
        Err(error) => {
            error_log::record_failure(
                "patch_failed",
                "sanitize_cached_model_catalog",
                format!("{error:#}"),
                serde_json::json!({
                    "fallback": "codex_builtin_catalog",
                    "officialProvider": official_provider,
                }),
            );
            eprintln!("旧模型目录的原生网页搜索能力无法安全校正，改用 Codex 内置目录：{error:#}");
            false
        }
    };
    let catalog_available_for_runtime = match refresh_result {
        // Codex rejects an empty catalog even when writing it succeeded.
        Ok(count) => count > 0,
        Err(error) if model_catalog::is_runtime_model_cache_unavailable(&error) => {
            if catalog_available {
                eprintln!("本机官方模型缓存暂不含自定义目录必需字段，沿用上一份合法镜像");
            } else {
                eprintln!("本机官方模型缓存暂不含自定义目录必需字段，使用 Codex 内置模型目录");
            }
            catalog_available
        }
        Err(error) if catalog_available => {
            error_log::record_failure(
                "patch_failed",
                "refresh_model_catalog",
                format!("{error:#}"),
                serde_json::json!({
                    "fallback": "last_valid_catalog",
                    "officialProvider": official_provider,
                }),
            );
            eprintln!("刷新官方账号模型目录失败，沿用上一份合法镜像：{error:#}");
            true
        }
        Err(error) => {
            error_log::record_failure(
                "patch_failed",
                "refresh_model_catalog",
                format!("{error:#}"),
                serde_json::json!({
                    "fallback": "codex_builtin_catalog",
                    "officialProvider": official_provider,
                }),
            );
            eprintln!("刷新官方账号模型目录失败，临时使用 Codex 内置目录：{error:#}");
            false
        }
    };
    // Codex 根据启动目录决定请求能携带哪些速度档位，单官方账号也需要自己的声明。
    if custom_context && !catalog_available_for_runtime {
        return Err(model_catalog::ContextBudgetCatalogError(anyhow::anyhow!(
            model_catalog::CUSTOM_CONTEXT_CATALOG_UNAVAILABLE
        ))
        .into());
    }
    if plugin_context && !catalog_available_for_runtime {
        anyhow::bail!("插件模型需要可用的运行时模型目录，请恢复目录后重试");
    }
    let use_official_catalog = should_install_codey_model_catalog(
        use_builtin_official_catalog,
        catalog_available_for_runtime,
        custom_context
            || config.needs_route_speed_catalog()
            || (use_builtin_official_catalog
                && catalog_available_for_runtime
                && has_official_context_default),
    );
    let model_state = match selection_result {
        Ok(state) => state,
        Err(error) => {
            error_log::record_failure(
                "patch_failed",
                "read_model_catalog_selection",
                format!("{error:#}"),
                serde_json::json!({
                    "fallback": "empty_default_model",
                    "officialProvider": official_provider,
                }),
            );
            model_catalog::ModelSelectionState::default()
        }
    };
    Ok(StartupModelCatalog {
        use_official_catalog,
        model_state,
    })
}

async fn prepare_codex_startup_state(
    config: &CodeyConfig,
    current_profile: &ProviderProfile,
    home: &std::path::Path,
    local_router: &RuntimeRouterEndpoint,
    startup_catalog: StartupModelCatalog,
) -> Result<PreparedProviderState> {
    let StartupModelCatalog {
        use_official_catalog,
        model_state,
    } = startup_catalog;
    let runtime_config_home = home.to_path_buf();
    let runtime_local_router = local_router.clone();
    let stream_max_retries = config.stream_max_retries;
    let runtime_default_model = runtime_default_model(config, use_official_catalog, &model_state);
    let runtime_model_contexts = config.runtime_enabled_model_contexts();
    let remote_compaction_models = config.runtime_remote_compaction_model_aliases();
    let olem_enabled = config.olem_enabled;
    let scope_guard = config.scope_guard;
    let config_for_blocking = config.clone();
    let mut runtime_subagent_config = config.clone();
    runtime_subagent_config.active_profile_id = current_profile.id.clone();
    subagent_policy::reconcile_with_model_state(&mut runtime_subagent_config, Some(&model_state));
    let runtime_config = tokio::task::spawn_blocking(move || {
        let required_catalog_models = crate::codex_config::runtime_required_catalog_models(
            &config_for_blocking,
            &runtime_config_home,
            use_official_catalog,
        );
        let runtime_roles_config = startup_router_subagent_runtime_config(
            &mut runtime_subagent_config,
            use_official_catalog,
            &runtime_config_home,
        );
        let subagent_optimization = runtime_subagent_config.subagent_optimization;
        let subagent_model = runtime_roles_config.subagent_model.clone();
        let subagent_reasoning_effort = runtime_subagent_config.subagent_reasoning_effort.clone();
        let subagent_roles = runtime_roles_config.subagent_roles.clone();
        let applied = apply_runtime_router_config(
            &runtime_config_home,
            RuntimeRouterConfigOptions {
                local_router: Some(&runtime_local_router),
                remote_compaction_models: Some(&remote_compaction_models),
                use_official_catalog,
                model_contexts: Some(&runtime_model_contexts),
                required_catalog_models: &required_catalog_models,
                default_model: runtime_default_model.as_deref(),
                olem_enabled,
                olem_local: runtime_subagent_config.olem_local.as_ref(),
                subagent_optimization,
                subagent_model: &subagent_model,
                subagent_reasoning_effort: &subagent_reasoning_effort,
                subagent_roles: Some(&subagent_roles),
                scope_guard,
                stream_max_retries,
            },
        )?;
        let context_budgets = model_catalog::RuntimeContextBudgets::from_catalog(
            &runtime_config_home,
            &runtime_subagent_config,
            applied.model_catalog_path.as_deref(),
            applied.global_context_budget,
        )?;
        Ok::<_, anyhow::Error>(PreparedProviderState {
            olem_active: applied.olem_active,
            olem_startup_error: applied.olem_startup_error,
            runtime_config: runtime_subagent_config,
            runtime_config_overrides: applied.runtime_config_overrides,
            context_budgets,
            startup_model_catalog_path: applied.model_catalog_path,
            startup_used_codey_catalog: use_official_catalog,
            global_context_budget: applied.global_context_budget,
            context_budget_lease_active: applied.context_budget_lease_active,
        })
    })
    .await
    .map_err(|error| {
        let error = anyhow::Error::new(error).context("应用运行时 Provider 配置任务异常退出");
        error_log::record_failure(
            "patch_failed",
            "apply_runtime_router_config",
            format!("{error:#}"),
            serde_json::json!({
                "profile": current_profile.name,
                "provider": ROUTER_PROVIDER_ID,
                "olemEnabled": config.olem_enabled,
                "subagentOptimization": config.subagent_optimization,
                "taskJoinFailed": true,
            }),
        );
        error
    })?;
    runtime_config.map_err(|error| {
        error_log::record_failure(
            "patch_failed",
            "apply_runtime_router_config",
            format!("{error:#}"),
            serde_json::json!({
                "profile": current_profile.name,
                "provider": ROUTER_PROVIDER_ID,
                "olemEnabled": config.olem_enabled,
                "subagentOptimization": config.subagent_optimization,
            }),
        );
        error
    })
}

fn startup_router_subagent_runtime_config(
    runtime_config: &mut CodeyConfig,
    route_catalog_installed: bool,
    home: &std::path::Path,
) -> CodeyConfig {
    match validated_router_subagent_runtime_config(runtime_config, route_catalog_installed, home) {
        Ok(roles) => roles,
        Err(error) => {
            runtime_config.subagent_optimization = false;
            let message = format!(
                "本次启动已停用子代理增强，Codey 将继续启动；已保留原设置，修复模型线路后重启可恢复。原因：{error:#}"
            );
            error_log::record_failure_with_metadata(
                "subagent_optimization_unavailable",
                "prepare_startup_subagent_config",
                &message,
                error_log::FailureMetadata {
                    stage: Some("startup.subagent_config".to_string()),
                    recoverable: Some(true),
                },
                serde_json::json!({
                    "fallback": "disable_subagent_optimization_for_current_launch",
                    "routeCatalogInstalled": route_catalog_installed,
                }),
            );
            eprintln!("{message}");
            runtime_config.clone()
        }
    }
}

type PetSlimTaskResult =
    std::result::Result<Result<pet_slim_patch::PetSlimReport>, tokio::task::JoinError>;

async fn configure_startup_pet(home: &std::path::Path, slim_codex_pet: bool) -> PetSlimTaskResult {
    let pet_home = home.to_path_buf();
    tokio::task::spawn_blocking(move || pet_slim_patch::configure(&pet_home, slim_codex_pet)).await
}

async fn stop_runtime_watcher(
    shutdown: &Mutex<Option<oneshot::Sender<()>>>,
    task: &Mutex<Option<tokio::task::JoinHandle<()>>>,
    failure_event: &'static str,
    failure_operation: &'static str,
    failure_message: &'static str,
) {
    if let Some(sender) = shutdown.lock().await.take() {
        let _ = sender.send(());
    }
    let task = task.lock().await.take();
    if let Some(task) = task
        && let Err(error) = task.await
    {
        error_log::record_failure(
            failure_event,
            failure_operation,
            error.to_string(),
            serde_json::json!({}),
        );
        eprintln!("{failure_message}：{error}");
    }
}

fn injection_failure_cleanup_operation() -> &'static str {
    #[cfg(windows)]
    {
        "cleanup_windows_after_injection_failure"
    }
    #[cfg(target_os = "macos")]
    {
        "cleanup_macos_after_injection_failure"
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        "cleanup_unix_after_injection_failure"
    }
    #[cfg(not(any(unix, windows)))]
    {
        "cleanup_after_injection_failure"
    }
}

struct RuntimeConfigRestoreContext<'a> {
    home: &'a std::path::Path,
    local_router_enabled: bool,
}

/// 启动尚未完成时也要保留整个进程树的清理责任，直到 stop 确认成功。
pub(crate) struct PendingRuntimeCleanup {
    home: PathBuf,
    app_dir: PathBuf,
    process_id: Option<u32>,
    #[cfg(unix)]
    unix_processes: UnixCodexProcesses,
    child: Arc<Mutex<Option<Child>>>,
    local_router_enabled: bool,
    local_router: Mutex<Option<LocalRouter>>,
}

#[derive(Debug)]
struct PendingStartupFailure {
    cleanup: Arc<PendingRuntimeCleanup>,
    message: String,
}

impl std::fmt::Debug for PendingRuntimeCleanup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingRuntimeCleanup")
            .field("app_dir", &self.app_dir)
            .field("process_id", &self.process_id)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Display for PendingStartupFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PendingStartupFailure {}

impl PendingRuntimeCleanup {
    pub(crate) fn from_error(error: &anyhow::Error) -> Option<Arc<Self>> {
        error
            .downcast_ref::<PendingStartupFailure>()
            .map(|failure| Arc::clone(&failure.cleanup))
    }

    async fn stop_processes(&self) -> Result<()> {
        #[cfg(unix)]
        return self.unix_processes.stop().await;
        #[cfg(windows)]
        return terminate_windows_codex_processes(&self.app_dir, self.process_id).await;
        #[cfg(not(any(unix, windows)))]
        Ok(())
    }

    pub(crate) async fn stop(&self) -> Result<()> {
        let result = self
            .stop_with_cleanup(
                self.stop_processes(),
                restore_runtime_config_for_router_mode(&self.home, self.local_router_enabled),
            )
            .await;
        if let Err(error) = &result {
            error_log::record_failure(
                "cleanup_failed",
                "retry_failed_runtime_start_cleanup",
                format!("{error:#}"),
                serde_json::json!({"appPath": self.app_dir, "processId": self.process_id}),
            );
        }
        result
    }

    async fn stop_with_cleanup(
        &self,
        process_stop: impl std::future::Future<Output = Result<()>>,
        config_restore: impl std::future::Future<Output = Result<()>>,
    ) -> Result<()> {
        process_stop.await.context("清理 Codex 遗留进程失败")?;
        #[cfg(windows)]
        crate::desktop_evidence::pipe::close().await;
        if let Some(child) = self.child.lock().await.take() {
            reap_child_after_cleanup(child, "reap_child_after_failed_start_cleanup").await;
        }
        config_restore.await.context("恢复 Codex 配置失败")?;
        let mut router = self.local_router.lock().await;
        if let Some(router) = router.as_ref() {
            router.stop().await.context("关闭本地线路路由失败")?;
        }
        router.take();
        Ok(())
    }

    pub(crate) async fn reap_owned_child_before_exit(&self) -> Result<()> {
        // 局部回收不完成进程树清理，不恢复配置，也不释放路由。
        process::reap_owned_child_before_exit(&self.child).await
    }
}

async fn cleanup_initial_renderer_failure(
    cleanup: Arc<PendingRuntimeCleanup>,
    error: anyhow::Error,
    process_stop: impl std::future::Future<Output = Result<()>>,
    config_restore: impl std::future::Future<Output = Result<()>>,
) -> anyhow::Error {
    match cleanup
        .stop_with_cleanup(process_stop, config_restore)
        .await
    {
        Ok(()) => error,
        Err(stop_error) => {
            error_log::record_failure(
                "cleanup_failed",
                injection_failure_cleanup_operation(),
                format!("{stop_error:#}"),
                serde_json::json!({"appPath": cleanup.app_dir, "processId": cleanup.process_id}),
            );
            PendingStartupFailure {
                cleanup,
                message: format!(
                    "{error:#}；Codex 注入失败后的清理尚未完成，请退出残留 Codex 后重试：{stop_error:#}"
                ),
            }
            .into()
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn inject_initial_renderer(
    debug_port: u16,
    handler: codey_runtime_core::bridge::BridgeHandler,
    injection_scripts: &cdp::PreparedInjectionScripts,
    app_dir: &std::path::Path,
    spawned: &mut SpawnedCodex,
    child: &Arc<Mutex<Option<Child>>>,
    restore_context: RuntimeConfigRestoreContext<'_>,
    prefetched_target: Option<crate::target_prefetch::PrefetchTask>,
) -> Result<cdp::InjectedTarget> {
    let failure = match cdp::retry_inject_with_scripts(
        debug_port,
        handler,
        injection_scripts,
        cdp::InjectionRetrySource::Startup,
        prefetched_target,
    )
    .await
    {
        Ok(target) => return Ok(target),
        Err(failure) => failure,
    };
    #[cfg(windows)]
    if let Some(process) = &mut spawned.startup_process {
        let _ = process.refresh();
        spawned.process_id = Some(process.process_id());
    }
    let error_message = format!("{failure:#}");
    let failure_detail = failure.detail().map(str::to_string);
    let failure_metadata = error_log::FailureMetadata {
        stage: Some("startup.renderer_injection".to_string()),
        recoverable: Some(false),
    };
    let error = recovery::recoverable(failure.into_error());
    error_log::record_failure_with_metadata(
        "injection_failed",
        "inject_cdp_bridge",
        error_message,
        failure_metadata,
        serde_json::json!({
            "appPath": app_dir,
            "debugPort": debug_port,
            "processId": spawned.process_id,
            "lastError": failure_detail,
        }),
    );

    let cleanup = Arc::new(PendingRuntimeCleanup {
        home: restore_context.home.to_path_buf(),
        app_dir: app_dir.to_path_buf(),
        process_id: spawned.process_id,
        #[cfg(unix)]
        unix_processes: std::mem::take(&mut spawned.unix_processes),
        child: Arc::clone(child),
        local_router_enabled: restore_context.local_router_enabled,
        local_router: Mutex::new(None),
    });
    Err(cleanup_initial_renderer_failure(
        Arc::clone(&cleanup),
        error,
        cleanup.stop_processes(),
        restore_runtime_config_for_router_mode(
            restore_context.home,
            restore_context.local_router_enabled,
        ),
    )
    .await)
}

struct InjectionWatchdog {
    statuses: Arc<RwLock<Arc<[cdp::InjectionScriptStatus]>>>,
    websocket_url: Arc<RwLock<Arc<str>>>,
    shutdown: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

fn spawn_injection_watchdog(
    injected_target: cdp::InjectedTarget,
    debug_port: u16,
    handler: codey_runtime_core::bridge::BridgeHandler,
    injection_scripts: cdp::PreparedInjectionScripts,
) -> InjectionWatchdog {
    let statuses = Arc::new(RwLock::new(injected_target.injection_statuses()));
    let websocket_url = Arc::new(RwLock::new(injected_target.websocket_url_arc()));
    let (shutdown, mut shutdown_rx) = oneshot::channel();
    let watchdog_statuses = statuses.clone();
    let watchdog_websocket_url = websocket_url.clone();
    let watchdog_scripts = injection_scripts;
    let task = tokio::spawn(async move {
        let mut retry_interval = CDP_WATCHDOG_INTERVAL;
        let mut target = injected_target;
        let mut failure_counters = InjectionFailureCounters::default();
        let mut reported_health: Option<InjectionHealth> = None;
        let mut endpoint_losses: u8 = 0;
        let mut confirm_unhealthy = false;
        'watchdog: loop {
            // 泵已结束而重建失败时不再监听，否则会跳过重试间隔空转。
            let pump_running = !target.pump_finished();
            let wait = if confirm_unhealthy {
                CDP_WATCHDOG_UNHEALTHY_CONFIRM_INTERVAL
            } else {
                retry_interval
            };
            tokio::select! {
                biased;
                _ = &mut shutdown_rx => break,
                _ = target.pump_closed(), if pump_running => {}
                _ = tokio::time::sleep(wait) => {}
            }
            // A finished message pump means the in-page bridge can no longer
            // reach the backend at all. Probing again cannot change that, so
            // rebuild immediately instead of waiting for the next verdict.
            let health = if target.pump_finished() {
                InjectionHealth::BridgeClosed
            } else {
                tokio::select! {
                    biased;
                    _ = &mut shutdown_rx => break 'watchdog,
                    result = cdp::is_target_healthy(target.websocket_url()) => {
                        match result {
                            Ok(cdp::TargetHealth::Healthy) => InjectionHealth::Healthy,
                            Ok(cdp::TargetHealth::Unhealthy) => InjectionHealth::Unhealthy,
                            Ok(cdp::TargetHealth::Unresponsive) => InjectionHealth::Unresponsive,
                            Ok(cdp::TargetHealth::Busy) => {
                                // The renderer answered CDP but the in-page bridge
                                // round-trip missed its budget: the bridge is still
                                // installed, the page is just busy. Reinjecting
                                // would pile more script work onto a stalled page.
                                InjectionHealth::Inconclusive
                            }
                            Err(error) => {
                                let requires_rediscovery =
                                    cdp::target_health_error_requires_rediscovery(&error);
                                error_log::record_failure_async(
                                    "injection_health_check_failed",
                                    "check_cdp_bridge_health",
                                    format!("{error:#}"),
                                    serde_json::json!({
                                        "websocketUrl": target.websocket_url(),
                                        "requiresTargetRediscovery": requires_rediscovery,
                                    }),
                                )
                                .await;
                                if requires_rediscovery {
                                    // The saved /devtools/page endpoint no longer
                                    // accepts CDP traffic. Rediscover immediately;
                                    // retrying this URL cannot repair a replaced
                                    // Windows renderer target.
                                    InjectionHealth::TargetUnavailable
                                } else {
                                    // A busy renderer can miss the diagnostic
                                    // deadline while its bridge remains installed.
                                    // Reinjecting in that state adds more CDP/script
                                    // work to an already stalled page.
                                    InjectionHealth::Inconclusive
                                }
                            }
                        }
                    }
                }
            };
            // Record every transition once so a stuck bridge leaves a trace in
            // the runtime log. Probing is periodic, so steady states stay quiet.
            if reported_health != Some(health) {
                let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                    "bridge.health_changed",
                    serde_json::json!({
                        "health": health.as_str(),
                        "previous": reported_health
                            .map_or("startup", InjectionHealth::as_str),
                        "websocketUrl": target.websocket_url(),
                        "counters": failure_counters.snapshot(),
                    }),
                );
                reported_health = Some(health);
            }
            if health == InjectionHealth::Healthy {
                if endpoint_losses > 0 {
                    *watchdog_statuses.write().await = target.injection_statuses();
                }
                endpoint_losses = 0;
                retry_interval = CDP_WATCHDOG_INTERVAL;
            }
            let reinject = watchdog_should_reinject(&mut failure_counters, health);
            confirm_unhealthy = !reinject && health == InjectionHealth::Unhealthy;
            if !reinject {
                continue;
            }
            let reinjection = tokio::select! {
                biased;
                _ = &mut shutdown_rx => break 'watchdog,
                result = cdp::retry_inject_with_scripts(
                    debug_port,
                    handler.clone(),
                    &watchdog_scripts,
                    cdp::InjectionRetrySource::Watchdog,
                    None,
                ) => result,
            };
            match reinjection {
                Ok(reinjected) => {
                    let next_statuses = reinjected.injection_statuses();
                    let next_websocket_url = reinjected.websocket_url_arc();
                    let previous = std::mem::replace(&mut target, reinjected);
                    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                        "bridge.reinjected",
                        serde_json::json!({
                            "reason": health.as_str(),
                            "previousWebsocketUrl": previous.websocket_url(),
                            "websocketUrl": next_websocket_url.as_ref(),
                        }),
                    );
                    *watchdog_statuses.write().await = next_statuses;
                    *watchdog_websocket_url.write().await = next_websocket_url;
                    previous.close().await;
                    failure_counters = InjectionFailureCounters::default();
                    endpoint_losses = 0;
                    retry_interval = CDP_WATCHDOG_INTERVAL;
                }
                Err(error) => {
                    let endpoint_unreachable = error.debug_endpoint_unreachable();
                    let error_message = format!("{error:#}");
                    // 低频恢复中的相同端点故障不重复写错误日志；阶段变化仍记录。
                    if !endpoint_unreachable || endpoint_losses < CDP_WATCHDOG_ENDPOINT_LOSS_LIMIT {
                        tokio::select! {
                            biased;
                            _ = &mut shutdown_rx => break 'watchdog,
                            _ = error_log::record_failure_with_metadata_async(
                                "injection_failed",
                                "reinject_cdp_bridge",
                                error_message.clone(),
                                error_log::FailureMetadata {
                                    stage: Some("runtime.renderer_reinjection".to_string()),
                                    recoverable: Some(true),
                                },
                                serde_json::json!({
                                    "debugPort": debug_port,
                                    "lastError": error.detail(),
                                    "debugEndpointUnreachable": endpoint_unreachable,
                                }),
                            ) => {}
                        }
                        eprintln!("Codey CDP bridge 恢复失败：{error_message}");
                    }
                    failure_counters = InjectionFailureCounters::after_failed_reinjection();
                    endpoint_losses = if endpoint_unreachable {
                        endpoint_losses.saturating_add(1)
                    } else {
                        0
                    };
                    if endpoint_losses >= CDP_WATCHDOG_ENDPOINT_LOSS_LIMIT {
                        *watchdog_statuses.write().await = watchdog_scripts
                            .statuses_with_error("Codex 调试连接暂时不可用，Codey 将继续自动恢复");
                        if retry_interval != CDP_WATCHDOG_ENDPOINT_RETRY_INTERVAL {
                            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                                "bridge.recovery_backoff",
                                serde_json::json!({
                                    "debugPort": debug_port,
                                    "consecutiveEndpointLosses": endpoint_losses,
                                    "retryIntervalMs": CDP_WATCHDOG_ENDPOINT_RETRY_INTERVAL.as_millis(),
                                }),
                            );
                        }
                        retry_interval = CDP_WATCHDOG_ENDPOINT_RETRY_INTERVAL;
                    } else {
                        *watchdog_statuses.write().await = watchdog_scripts.statuses_with_error(
                            format!("脚本重新注入失败，将继续自动恢复：{error_message}"),
                        );
                        retry_interval = CDP_WATCHDOG_INTERVAL;
                    }
                }
            }
        }
        target.close().await;
    });
    InjectionWatchdog {
        statuses,
        websocket_url,
        shutdown,
        task,
    }
}

struct StartupStorageState {
    app_dir: PathBuf,
    session_maintenance: SessionMaintenanceSummary,
}

struct StartupPatchState {
    debug_port: u16,
    native_resume_url: Option<String>,
}

struct SpawnedRenderer {
    app_dir: PathBuf,
    spawned: SpawnedCodex,
    child: Arc<Mutex<Option<Child>>>,
    maintenance: MaintenanceStatus,
    injected_target: cdp::InjectedTarget,
}

struct RuntimeWatchers {
    injection_statuses: Arc<RwLock<Arc<[cdp::InjectionScriptStatus]>>>,
    injection_websocket_url: Arc<RwLock<Arc<str>>>,
    watchdog_shutdown: oneshot::Sender<()>,
    watchdog_task: tokio::task::JoinHandle<()>,
    exit_watchdog_shutdown: oneshot::Sender<()>,
    exit_watchdog_task: tokio::task::JoinHandle<()>,
    codex_exit: oneshot::Receiver<CodexExit>,
}

struct RuntimeWatcherInputs {
    injected_target: cdp::InjectedTarget,
    debug_port: u16,
    handler: codey_runtime_core::bridge::BridgeHandler,
    injection_scripts: cdp::PreparedInjectionScripts,
    child: Arc<Mutex<Option<Child>>>,
    process_id: Option<u32>,
    #[cfg(windows)]
    startup_process: Option<WindowsStartupProcess>,
}

/// Accumulates per-stage durations for `CodeyRuntime::start` and writes one
/// `launcher.startup_timings` diagnostic record with the total.
struct StartupStageTimings {
    started: Instant,
    previous: Instant,
    stages: Vec<(&'static str, u64)>,
}

impl Default for StartupStageTimings {
    fn default() -> Self {
        let started = Instant::now();
        Self {
            started,
            previous: started,
            stages: Vec::new(),
        }
    }
}

impl StartupStageTimings {
    fn mark(&mut self, stage: &'static str) {
        let now = Instant::now();
        self.stages
            .push((stage, now.duration_since(self.previous).as_millis() as u64));
        self.previous = now;
    }

    /// Records a branch that ran concurrently inside the current stage.
    fn branch(&mut self, stage: &'static str, elapsed: std::time::Duration) {
        self.stages.push((stage, elapsed.as_millis() as u64));
    }

    fn report(&self) {
        let mut detail = serde_json::Map::new();
        for (stage, millis) in &self.stages {
            detail.insert((*stage).to_string(), serde_json::json!(millis));
        }
        detail.insert(
            "totalMs".to_string(),
            serde_json::json!(self.started.elapsed().as_millis() as u64),
        );
        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
            "launcher.startup_timings",
            serde_json::Value::Object(detail),
        );
    }
}

fn resolve_startup_profile(config: &CodeyConfig) -> Result<ProviderProfile> {
    let current_profile = config
        .effective_runtime_default_target()
        .and_then(|target| {
            config
                .profiles
                .iter()
                .find(|profile| profile.id == target.route_id)
                .cloned()
        })
        .or_else(|| {
            config
                .profiles
                .iter()
                .find(|profile| profile.enabled)
                .cloned()
        })
        .or_else(|| config.active_profile())
        .ok_or_else(|| anyhow::anyhow!("找不到全局默认模型所属的 Codex 线路"))?;
    if current_profile.enabled {
        if current_profile.official_account && !config.official_route_usable(&current_profile) {
            anyhow::bail!("当前线路需要官方账号登录，但本次 Codex 启动未检测到可用的官方登录态");
        }
        // The empty default placeholder is the first-run / no-route state. It
        // is allowed by profile validation so the console can open; requiring
        // an API URL here would exit before the user can add a route.
        if !config.needs_initial_route_import() {
            current_profile.validate().map_err(anyhow::Error::msg)?;
        }
    }
    Ok(current_profile)
}

async fn prepare_startup_storage(
    home: &std::path::Path,
    config: &CodeyConfig,
    current_profile: Option<&ProviderProfile>,
    stage_timings: &mut StartupStageTimings,
) -> Result<(StartupStorageState, Option<StartupModelCatalog>)> {
    let started = Instant::now();
    let mut app_resolved_done = None;
    let mut stop_codex_done = None;
    let mut session_maintenance_done = None;
    let mut model_catalog_done = None;
    let mut pet_slim_done = None;
    let preparation = async {
        let app_dir = resolve_configured_codex_app_dir(config).await?;
        app_resolved_done = Some(started.elapsed());
        // Session repair must never race a live Codex writer. Stopping the old
        // runtime first also gives SQLite and rollout buffers a chance to flush
        // before any permanent maintenance is applied.
        prepare_codex_for_launch(&app_dir).await?;
        stop_codex_done = Some(started.elapsed());

        // Session repair, catalog prep, and pet slim patch touch disjoint files.
        // Run them together once the old Codex writer has stopped.
        let (session_maintenance, startup_catalog, ()) = tokio::join!(
            async {
                let result = run_startup_session_maintenance(home).await;
                session_maintenance_done = Some(started.elapsed());
                result
            },
            async {
                let result = match current_profile {
                    Some(profile) => prepare_startup_model_catalog(config, profile, home, &app_dir)
                        .await
                        .map(Some),
                    None => Ok(None),
                };
                model_catalog_done = Some(started.elapsed());
                result
            },
            async {
                apply_startup_pet_slim(home, config.slim_codex_pet).await;
                pet_slim_done = Some(started.elapsed());
            }
        );
        Ok::<_, anyhow::Error>((
            StartupStorageState {
                app_dir,
                session_maintenance: session_maintenance?,
            },
            startup_catalog?,
        ))
    }
    .await;
    // Offsets from the stage start: the branches overlap.
    for (stage, done) in [
        ("storage.appResolvedMs", app_resolved_done),
        ("storage.stopCodexDoneMs", stop_codex_done),
        ("storage.sessionMaintenanceDoneMs", session_maintenance_done),
        ("storage.modelCatalogDoneMs", model_catalog_done),
        ("storage.petSlimDoneMs", pet_slim_done),
    ] {
        if let Some(done) = done {
            stage_timings.branch(stage, done);
        }
    }
    preparation
}

fn native_subagent_runtime_config(config: &CodeyConfig) -> CodeyConfig {
    let mut runtime_config = config.clone();
    runtime_config.subagent_model =
        crate::commands::native_upstream_model(config, &config.subagent_model);
    for selection in runtime_config.subagent_roles.values_mut() {
        selection.model = crate::commands::native_upstream_model(config, &selection.model);
    }
    runtime_config
}

fn reconciled_native_subagent_runtime_config(
    saved_config: &CodeyConfig,
    home: &std::path::Path,
) -> CodeyConfig {
    let mut runtime_config = native_subagent_runtime_config(saved_config);
    // Read selection state from the original selectors. The runtime copy has
    // already expanded them once, and its raw ids can also look like aliases.
    if let Ok(model_state) = crate::commands::native_subagent_model_state(saved_config, home) {
        subagent_policy::reconcile_with_model_state(&mut runtime_config, Some(&model_state));
    }
    runtime_config
}

async fn prepare_native_runtime_state(
    home: &std::path::Path,
    config: &CodeyConfig,
) -> Result<PreparedProviderState> {
    let runtime_config_home = home.to_path_buf();
    let olem_enabled = config.olem_enabled;
    let subagent_optimization = config.subagent_optimization;
    let scope_guard = config.scope_guard;
    let stream_max_retries = config.stream_max_retries;
    let native_subagent_config = config.clone();
    let (runtime_config, applied) = tokio::task::spawn_blocking(move || {
        let native_subagent_config = reconciled_native_subagent_runtime_config(
            &native_subagent_config,
            &runtime_config_home,
        );
        let applied = apply_runtime_router_config(
            &runtime_config_home,
            RuntimeRouterConfigOptions {
                local_router: None,
                remote_compaction_models: None,
                use_official_catalog: false,
                model_contexts: None,
                required_catalog_models: &Default::default(),
                default_model: None,
                olem_enabled,
                olem_local: native_subagent_config.olem_local.as_ref(),
                subagent_optimization,
                subagent_model: &native_subagent_config.subagent_model,
                subagent_reasoning_effort: &native_subagent_config.subagent_reasoning_effort,
                subagent_roles: Some(&native_subagent_config.subagent_roles),
                scope_guard,
                stream_max_retries,
            },
        )?;
        Ok::<_, anyhow::Error>((native_subagent_config, applied))
    })
    .await
    .map_err(|error| {
        anyhow::Error::new(error).context("应用原生 Provider 运行配置任务异常退出")
    })??;
    Ok(PreparedProviderState {
        olem_active: applied.olem_active,
        olem_startup_error: applied.olem_startup_error,
        runtime_config,
        runtime_config_overrides: applied.runtime_config_overrides,
        context_budgets: Default::default(),
        startup_model_catalog_path: applied.model_catalog_path,
        startup_used_codey_catalog: false,
        global_context_budget: applied.global_context_budget,
        context_budget_lease_active: applied.context_budget_lease_active,
    })
}

async fn apply_startup_pet_slim(home: &std::path::Path, slim_codex_pet: bool) {
    let pet_result = configure_startup_pet(home, slim_codex_pet).await;
    match pet_result {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            error_log::record_failure_with_metadata(
                "patch_failed",
                "configure_codex_pet_slim",
                format!("{error:#}"),
                error_log::FailureMetadata {
                    stage: Some("startup.pet_slim".to_string()),
                    recoverable: Some(true),
                },
                serde_json::json!({
                    "enabled": slim_codex_pet,
                    "fallback": "continue_startup",
                }),
            );
        }
        Err(error) => {
            error_log::record_failure_with_metadata(
                "patch_failed",
                "configure_codex_pet_slim",
                error.to_string(),
                error_log::FailureMetadata {
                    stage: Some("startup.pet_slim".to_string()),
                    recoverable: Some(true),
                },
                serde_json::json!({
                    "enabled": slim_codex_pet,
                    "taskJoinFailed": true,
                    "fallback": "continue_startup",
                }),
            );
        }
    }
}

fn select_startup_debug_port() -> Result<StartupPatchState> {
    // The vendored helper only probes the port on Windows. A busy 9229 on macOS
    // (another Node/Electron debugger) otherwise leaves Chromium without a
    // remote-debugging port and the injection times out after 30 s.
    select_startup_debug_port_with(|| {
        codey_runtime_core::ports::try_select_packaged_codex_debug_port_with(
            9229,
            true,
            codey_runtime_core::ports::can_bind_loopback_port,
            codey_runtime_core::ports::try_find_available_loopback_port,
        )
    })
}

fn select_startup_debug_port_with(
    select_debug_port: impl FnOnce() -> std::io::Result<u16>,
) -> Result<StartupPatchState> {
    let debug_port = select_debug_port().context("无法为 Codex 分配本地调试端口")?;
    anyhow::ensure!(debug_port != 0, "无法为 Codex 分配有效的本地调试端口");
    Ok(StartupPatchState {
        debug_port,
        native_resume_url: None,
    })
}

async fn spawn_and_inject_runtime(
    home: &std::path::Path,
    config: &CodeyConfig,
    handler: &codey_runtime_core::bridge::BridgeHandler,
    injection_scripts: &cdp::PreparedInjectionScripts,
    mut storage: StartupStorageState,
    patch: &StartupPatchState,
    runtime_config_overrides: &[String],
) -> Result<SpawnedRenderer> {
    let spawn_inject_started = Instant::now();
    let launch_proxy =
        match crate::launch_proxy::CodexLaunchProxy::resolve(&config.codex_launch_proxy)? {
            Some(plan) => Some(plan.start().await?),
            None => None,
        };
    // 资产补丁服务先于 Codex 拉起：端点一出现就挂上页面，Fetch 拦截赶在主窗口
    // 首次导航之前落位。调试端口在 Chromium 主进程就绪后先于 CLI 包装器握手
    // 可用，与其并行预取页面目标；spawn 失败时直接放弃即可。
    crate::renderer_asset_patch::start_service(
        patch.debug_port,
        config.slim_codex_pet,
        Some(crate::renderer_asset_patch::CodexPaths {
            app_dir: storage.app_dir.clone(),
            codex_home: home.to_path_buf(),
        }),
    );
    let target_prefetch = cdp::spawn_injectable_target_prefetch(patch.debug_port);
    let mut spawned = match spawn_codex(
        &mut storage.app_dir,
        patch.debug_port,
        config.slim_codex_pet,
        config.subagent_optimization,
        config.misc_model_catalog_id(),
        CodexLaunchOptions {
            #[cfg(windows)]
            local_router_enabled: config.local_router_enabled,
            gpu_launch_mode: config.gpu_launch_mode,
            launch_proxy: launch_proxy.as_ref(),
            #[cfg(any(windows, target_os = "macos"))]
            native_resume_url: patch.native_resume_url.as_deref(),
        },
        runtime_config_overrides,
    )
    .await
    {
        Ok(spawned) => spawned,
        Err(error) => {
            target_prefetch.abort();
            return Err(restore_runtime_config_after_error(
                home,
                config.local_router_enabled,
                error,
            )
            .await);
        }
    };
    let codex_spawn_ms = spawn_inject_started.elapsed().as_millis() as u64;
    let maintenance = MaintenanceStatus {
        session_status: storage.session_maintenance.status,
        session_files_fixed: storage.session_maintenance.files_fixed,
        sqlite_rows_updated: storage.session_maintenance.sqlite_rows_updated,
        ghost_tasks_pruned: storage.session_maintenance.ghost_tasks_pruned,
        performance_status: spawned.performance_status.clone(),
        performance_detail: spawned.performance_detail.clone(),
        startup_injection_mode: spawned.startup_injection_mode.clone(),
    };
    let child = Arc::new(Mutex::new(spawned.child.take()));
    let injected_target = inject_initial_renderer(
        patch.debug_port,
        handler.clone(),
        injection_scripts,
        &storage.app_dir,
        &mut spawned,
        &child,
        RuntimeConfigRestoreContext {
            home,
            local_router_enabled: config.local_router_enabled,
        },
        Some(target_prefetch),
    )
    .await?;
    let inject_renderer_ms = spawn_inject_started.elapsed().as_millis() as u64 - codex_spawn_ms;
    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
        "launcher.spawn_inject_timings",
        serde_json::json!({
            "codexSpawnAndCompatibilityMs": codex_spawn_ms,
            "rendererInjectionMs": inject_renderer_ms,
            "totalMs": spawn_inject_started.elapsed().as_millis() as u64,
        }),
    );
    Ok(SpawnedRenderer {
        app_dir: storage.app_dir,
        spawned,
        child,
        maintenance,
        injected_target,
    })
}

fn spawn_runtime_watchers(inputs: RuntimeWatcherInputs) -> RuntimeWatchers {
    let RuntimeWatcherInputs {
        injected_target,
        debug_port,
        handler,
        injection_scripts,
        child,
        process_id,
        #[cfg(windows)]
        startup_process,
    } = inputs;
    #[cfg(not(windows))]
    let _ = process_id;
    let InjectionWatchdog {
        statuses: injection_statuses,
        websocket_url: injection_websocket_url,
        shutdown: watchdog_shutdown,
        task: watchdog_task,
    } = spawn_injection_watchdog(injected_target, debug_port, handler, injection_scripts);
    let codex_exited = Arc::new(AtomicBool::new(false));
    #[cfg(windows)]
    let (exit_watchdog_shutdown, codex_exit, exit_watchdog_task) =
        spawn_codex_exit_watcher(child, process_id, startup_process, codex_exited);
    #[cfg(not(windows))]
    let (exit_watchdog_shutdown, codex_exit, exit_watchdog_task) =
        spawn_codex_exit_watcher(child, codex_exited);
    RuntimeWatchers {
        injection_statuses,
        injection_websocket_url,
        watchdog_shutdown,
        watchdog_task,
        exit_watchdog_shutdown,
        exit_watchdog_task,
        codex_exit,
    }
}

impl CodeyRuntime {
    pub async fn renderer_websocket_url(&self) -> Arc<str> {
        self.injection_websocket_url.read().await.clone()
    }

    pub async fn applied_model_config(&self) -> Arc<RuntimeModelConfig> {
        Arc::clone(&self.applied_model_config.read().await.snapshot)
    }

    pub(crate) fn context_budget_requires_restart(&self) -> bool {
        self.context_budget_restart_required.load(Ordering::Acquire)
    }

    /// `config.toml` 中存在未通过启动租约暂时移除的全局上下文预算时，新增单模型自定义预算需重启建立租约。
    pub(crate) fn unleased_global_context_blocks_custom_budgets(
        &self,
        config: &CodeyConfig,
    ) -> bool {
        config.local_router_enabled
            && self.global_context_budget.is_configured()
            && !self.context_budget_lease_active
            && !config.runtime_enabled_model_contexts().is_empty()
    }

    /// 配置要求运行期模型目录但当前未生成或未挂载任何生效目录时，提示重启以重新构建目录。
    pub(crate) fn missing_runtime_model_catalog_requires_restart(
        &self,
        config: &CodeyConfig,
    ) -> bool {
        self.runtime_catalog_sync_enabled
            && !self.has_active_model_catalog.load(Ordering::Acquire)
            && crate::commands::config_requires_codey_catalog_on_disk(config)
    }

    pub(crate) fn has_active_or_launch_model_catalog(&self) -> bool {
        self.has_active_model_catalog.load(Ordering::Acquire)
            || !self.applied_config.uses_builtin_official_model_catalog()
    }

    fn apply_global_context_budget_to_renderer_catalog(
        &self,
        catalog: &mut serde_json::Value,
        config: &CodeyConfig,
    ) {
        if !self.global_context_budget.is_configured() {
            return;
        }
        let Some(entries) = catalog["model_metadata"].as_array_mut() else {
            return;
        };
        let explicit_contexts: HashSet<String> = if self.context_budget_lease_active {
            config
                .runtime_enabled_model_contexts()
                .into_keys()
                .map(|model| model_id::key(&model))
                .collect()
        } else {
            HashSet::new()
        };
        for entry in entries {
            let Some(metadata) = entry.as_object_mut() else {
                continue;
            };
            let model_key = metadata
                .get("model")
                .and_then(serde_json::Value::as_str)
                .map(model_id::key);
            if model_key
                .as_deref()
                .is_some_and(|key| explicit_contexts.contains(key))
            {
                continue;
            }
            self.global_context_budget.apply(metadata);
        }
    }

    /// 仅正向目录应用更新待重启状态；回滚和页面重连不改变预算基线。
    pub(crate) fn apply_renderer_context_budgets(
        &self,
        catalog: &mut serde_json::Value,
        config: &CodeyConfig,
    ) {
        if self.applied_config.local_router_enabled {
            self.apply_global_context_budget_to_renderer_catalog(catalog, config);
            self.context_budget_restart_required
                .store(false, Ordering::Release);
            return;
        }
        let changed = self.context_budgets.pin_renderer_catalog(catalog);
        self.context_budget_restart_required
            .store(changed, Ordering::Release);
    }

    pub(crate) fn pin_renderer_context_budgets(
        &self,
        catalog: &mut serde_json::Value,
        config: &CodeyConfig,
    ) {
        if self.applied_config.local_router_enabled {
            self.apply_global_context_budget_to_renderer_catalog(catalog, config);
            return;
        }
        self.context_budgets.pin_renderer_catalog(catalog);
    }

    pub(crate) async fn sync_active_runtime_model_catalog(
        &self,
        default_home: &std::path::Path,
        delivered: &CodeyConfig,
    ) -> Result<Option<ActiveRuntimeModelCatalogSwap>> {
        if !delivered.local_router_enabled || !self.runtime_catalog_sync_enabled {
            return Ok(None);
        }
        #[cfg(test)]
        let (home, pointer_file, active_json_path) = match self.runtime_catalog_test_paths.as_ref()
        {
            Some((home, pointer, active)) => (home.clone(), pointer.clone(), active.clone()),
            None => (
                default_home.to_path_buf(),
                crate::codex_startup_patch::runtime_model_catalog_file_path(),
                crate::codex_startup_patch::runtime_active_model_catalog_json_path(),
            ),
        };
        #[cfg(not(test))]
        let (home, pointer_file, active_json_path) = (
            default_home.to_path_buf(),
            crate::codex_startup_patch::runtime_model_catalog_file_path(),
            crate::codex_startup_patch::runtime_active_model_catalog_json_path(),
        );
        let supports_websockets = (delivered.runtime_supports_websockets()
            != self.applied_config.runtime_supports_websockets())
        .then_some(delivered.runtime_supports_websockets());
        let stream_max_retries = (delivered.stream_max_retries
            != self.applied_config.stream_max_retries)
            .then_some(delivered.stream_max_retries);
        let startup_used_codey_catalog = self.startup_used_codey_catalog;
        let global_context_budget = self.global_context_budget;
        let context_budget_lease_active = self.context_budget_lease_active;
        let delivered = delivered.clone();
        let (next_pointer, previous_active_json) = tokio::task::spawn_blocking(move || {
            let official_only = delivered.uses_builtin_official_model_catalog();
            let needs_route_metadata = !delivered.runtime_model_contexts().is_empty()
                || !delivered.runtime_plugin_model_contexts().is_empty()
                || delivered.needs_route_speed_catalog()
                || (official_only && model_catalog::catalog_has_official_context_default(&home));
            let use_shared = (startup_used_codey_catalog
                || should_install_codey_model_catalog(official_only, true, needs_route_metadata))
                && model_catalog::is_available(&home);
            let has_user_catalog = crate::codex_config::runtime_model_catalog_path(
                &home,
                false,
                None,
                &Default::default(),
            )?
            .is_some();
            let mut previous_active_json: Option<Option<Vec<u8>>> = None;
            let resolved_path = if use_shared || has_user_catalog {
                let required = crate::codex_config::runtime_required_catalog_models(
                    &delivered, &home, use_shared,
                );
                let contexts = delivered.runtime_enabled_model_contexts();
                if let Some(base_path) = crate::codex_config::runtime_model_catalog_path(
                    &home,
                    use_shared,
                    Some(&contexts),
                    &required,
                )? {
                    let raw_bytes = std::fs::read(&base_path).with_context(|| {
                        format!("读取运行时模型目录失败：{}", base_path.display())
                    })?;
                    let mut projected_catalog: serde_json::Value =
                        serde_json::from_slice(&raw_bytes).with_context(|| {
                            format!("解析运行时模型目录失败：{}", base_path.display())
                        })?;
                    if let Some(models) = projected_catalog
                        .get_mut("models")
                        .and_then(serde_json::Value::as_array_mut)
                        && !models.is_empty()
                    {
                        if use_shared {
                            model_catalog::reproject_catalog_models_context(models, &delivered)?;
                            let websocket_keys = delivered
                                .runtime_websocket_model_aliases()
                                .into_iter()
                                .map(|alias| model_id::key(&alias))
                                .collect::<HashSet<_>>();
                            for model in models.iter_mut() {
                                if let Some(slug) =
                                    model.get("slug").and_then(serde_json::Value::as_str)
                                {
                                    model["prefer_websockets"] = serde_json::json!(
                                        websocket_keys.contains(&model_id::key(slug))
                                    );
                                }
                            }
                        }
                        if global_context_budget.is_configured() {
                            let explicit_contexts: HashSet<String> = if context_budget_lease_active
                            {
                                contexts.keys().map(|model| model_id::key(model)).collect()
                            } else {
                                HashSet::new()
                            };
                            for model in models.iter_mut() {
                                let Some(slug) = model
                                    .get("slug")
                                    .and_then(serde_json::Value::as_str)
                                    .map(model_id::key)
                                else {
                                    continue;
                                };
                                if explicit_contexts.contains(&slug) {
                                    continue;
                                }
                                if let Some(fields) = model.as_object_mut() {
                                    global_context_budget.apply(fields);
                                }
                            }
                        }
                        let mut bytes = serde_json::to_vec_pretty(&projected_catalog)
                            .context("序列化当前生效的运行时模型目录失败")?;
                        bytes.push(b'\n');
                        let old_active = if active_json_path.is_file() {
                            Some(std::fs::read(&active_json_path).with_context(|| {
                                format!(
                                    "备份旧的生效运行时模型目录失败：{}",
                                    active_json_path.display()
                                )
                            })?)
                        } else {
                            None
                        };
                        if old_active.as_deref() != Some(bytes.as_slice()) {
                            crate::fs_util::atomic_write_private_with_parent(
                                &active_json_path,
                                &bytes,
                            )?;
                            previous_active_json = Some(old_active);
                        }
                        Some(active_json_path.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let next_pointer = crate::codex_startup_patch::RuntimeModelCatalogPointer {
                path: resolved_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                hot_reloaded: resolved_path.is_some(),
                supports_websockets,
                stream_max_retries,
            };
            if let Err(error) =
                crate::codex_startup_patch::write_runtime_model_catalog_pointer_value_to(
                    &pointer_file,
                    &next_pointer,
                )
            {
                if let Some(old_active) = previous_active_json {
                    let _ = match old_active {
                        Some(bytes) => crate::fs_util::atomic_write_private_with_parent(
                            &active_json_path,
                            &bytes,
                        )
                        .map(|_| ()),
                        None => crate::fs_util::remove_file_if_exists(&active_json_path)
                            .map_err(anyhow::Error::from),
                    };
                }
                return Err(error);
            }
            Ok::<_, anyhow::Error>((next_pointer, previous_active_json))
        })
        .await
        .context("同步当前生效运行时模型目录任务异常退出")??;
        self.has_active_model_catalog
            .store(next_pointer.path.is_some(), Ordering::Release);
        let mut current = self.active_model_catalog_pointer.lock().await;
        let previous_pointer = current.clone();
        *current = next_pointer;
        Ok(Some(ActiveRuntimeModelCatalogSwap {
            previous_pointer,
            previous_active_json,
        }))
    }

    pub(crate) async fn restore_active_runtime_model_catalog(
        &self,
        swap: ActiveRuntimeModelCatalogSwap,
    ) {
        if !self.runtime_catalog_sync_enabled {
            return;
        }
        #[cfg(test)]
        let (pointer_file, active_json_path) = match self.runtime_catalog_test_paths.as_ref() {
            Some((_, pointer, active)) => (pointer.clone(), active.clone()),
            None => (
                crate::codex_startup_patch::runtime_model_catalog_file_path(),
                crate::codex_startup_patch::runtime_active_model_catalog_json_path(),
            ),
        };
        #[cfg(not(test))]
        let (pointer_file, active_json_path) = (
            crate::codex_startup_patch::runtime_model_catalog_file_path(),
            crate::codex_startup_patch::runtime_active_model_catalog_json_path(),
        );
        let previous_pointer_for_disk = swap.previous_pointer.clone();
        let previous_active_json = swap.previous_active_json;
        if let Err(error) = tokio::task::spawn_blocking(move || {
            if let Some(previous_bytes) = previous_active_json {
                let restore_result = match previous_bytes {
                    Some(bytes) => {
                        crate::fs_util::atomic_write_private_with_parent(&active_json_path, &bytes)
                            .map(|_| ())
                    }
                    None => crate::fs_util::remove_file_if_exists(&active_json_path)
                        .map_err(anyhow::Error::from),
                };
                if let Err(error) = restore_result {
                    eprintln!("Codey 回滚生效运行时模型目录内容失败：{error:#}");
                }
            }
            if let Err(error) =
                crate::codex_startup_patch::write_runtime_model_catalog_pointer_value_to(
                    &pointer_file,
                    &previous_pointer_for_disk,
                )
            {
                eprintln!("Codey 回滚运行时模型目录指针失败：{error:#}");
            }
        })
        .await
        {
            eprintln!("Codey 回滚运行时模型目录任务异常退出：{error}");
        }
        self.has_active_model_catalog
            .store(swap.previous_pointer.path.is_some(), Ordering::Release);
        *self.active_model_catalog_pointer.lock().await = swap.previous_pointer;
    }

    pub async fn applied_model_catalog_config(&self) -> CodeyConfig {
        self.applied_model_config.read().await.catalog.clone()
    }

    /// 会话启动时持有的官方账号；会话内的官方额度快照按它刷新，与随后
    /// 切换的默认账号无关。
    pub(crate) async fn session_official_account_id(&self) -> Option<String> {
        self.session_official_account_id.lock().await.clone()
    }

    pub async fn mark_model_config_applied(&self, config: &CodeyConfig) {
        *self.applied_model_config.write().await = AppliedModelConfig::new(config.clone());
    }

    pub(crate) fn validate_subagent_route_hot_reload(&self, config: &CodeyConfig) -> Result<()> {
        anyhow::ensure!(
            !self.subagent_routes_require_restart(config),
            "当前子代理使用内置模型目录，线路或模型变化需重启 Codex 后生效；已保留当前路由和角色配置"
        );
        Ok(())
    }

    pub(crate) fn subagent_routes_require_restart(&self, config: &CodeyConfig) -> bool {
        if self.applied_config.local_router_enabled
            && self.applied_config.subagent_optimization
            && !self.subagent_route_catalog_installed
        {
            // ponytail: raw-ID roles (including running children) pin the route map
            // until restart; live changes need explicit per-child route identity.
            let routes = |config: &CodeyConfig| {
                config
                    .runtime_model_targets()
                    .into_iter()
                    .map(|target| (target.provider_id, target.upstream_model, target.official))
                    .collect::<std::collections::BTreeSet<_>>()
            };
            return routes(&self.applied_config) != routes(config);
        }
        false
    }

    pub(crate) fn sync_local_router_routes(
        &self,
        config: &CodeyConfig,
    ) -> Result<Option<local_router::RouterSnapshotSwap>> {
        self.validate_subagent_route_hot_reload(config)?;
        Ok(self
            .local_router
            .as_ref()
            .map(|local_router| local_router.update_config(config)))
    }

    pub(crate) fn portable_compaction(
        &self,
        operation: &str,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.local_router
            .as_ref()
            .context("本地路由尚未启动")?
            .portable_compaction(operation, payload)
    }

    pub(crate) async fn interrupt_portable_compaction(
        &self,
        payload: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.local_router
            .as_ref()
            .context("本地路由尚未启动")?
            .interrupt_portable_compaction(payload)
            .await
    }

    pub(crate) fn revert_local_router_routes(&self, swap: local_router::RouterSnapshotSwap) {
        if let Some(local_router) = self.local_router.as_ref() {
            local_router.revert_config(swap);
        }
    }

    pub(crate) async fn reconfigure_request_log(
        &self,
        config: &RouteRequestLogConfig,
    ) -> Result<Option<RouteRequestLogReconfigure>> {
        let Some(local_router) = self.local_router.as_ref() else {
            return Ok(None);
        };
        local_router.reconfigure_request_log(config).await.map(Some)
    }

    pub(crate) async fn clear_request_logs(&self) -> Option<RouteRequestLogClearResult> {
        let local_router = self.local_router.as_ref()?;
        Some(local_router.clear_request_logs().await)
    }

    pub(crate) async fn request_log_health(
        &self,
    ) -> Option<crate::route_request_log::RouteRequestLogHealth> {
        Some(self.local_router.as_ref()?.request_log_health().await)
    }

    pub(crate) fn local_router_endpoint(&self) -> Option<RuntimeRouterEndpoint> {
        self.local_router.as_ref().map(LocalRouter::endpoint)
    }

    /// 页面状态条按当前可见会话 id 查询的实时统计；本地路由未启动时返回 None。
    pub(crate) fn conversation_stats_registry(
        &self,
    ) -> Option<Arc<crate::conversation_stats::ConversationStatsRegistry>> {
        Some(self.local_router.as_ref()?.request_log.session_stats())
    }

    pub async fn applied_subagent_config(&self) -> Arc<RuntimeSubagentConfig> {
        Arc::clone(&*self.applied_subagent_config.read().await)
    }

    pub async fn mark_subagent_config_applied(&self, config: &CodeyConfig) {
        *self.applied_subagent_config.write().await =
            Arc::new(RuntimeSubagentConfig::from_config(config));
        *self.subagent_restart_config.write().await = None;
    }

    pub(crate) async fn mark_subagent_config_requires_restart(&self, config: &CodeyConfig) {
        *self.subagent_restart_config.write().await =
            Some(RuntimeSubagentConfig::from_config(config));
    }

    pub(crate) async fn subagent_restart_config(&self) -> Option<RuntimeSubagentConfig> {
        self.subagent_restart_config.read().await.clone()
    }

    pub fn supports_subagent_config_hot_reload(&self, config: &CodeyConfig) -> bool {
        self.applied_config.subagent_optimization
            && config.subagent_optimization
            && self.applied_config.local_router_enabled == config.local_router_enabled
            && self.applied_config.same_olem_runtime(config)
    }

    pub(crate) fn subagent_reconcile_config(&self, config: &CodeyConfig) -> Result<CodeyConfig> {
        self.validate_subagent_route_hot_reload(config)?;
        if self.applied_config.local_router_enabled {
            validated_router_subagent_runtime_config(
                config,
                self.subagent_route_catalog_installed,
                codex_home(),
            )
        } else {
            Ok(native_subagent_runtime_config(config))
        }
    }

    pub async fn refresh_injection_statuses(&self) -> Arc<[cdp::InjectionScriptStatus]> {
        let websocket_url = self.injection_websocket_url.read().await.clone();
        let statuses = cdp::read_injection_statuses(&websocket_url, &self.injection_scripts)
            .await
            .unwrap_or_else(|error| {
                self.injection_scripts
                    .statuses_with_error(format!("实时生效自检失败：{error:#}"))
            });
        if self.injection_websocket_url.read().await.as_ref() != websocket_url.as_ref() {
            return self.injection_statuses.read().await.clone();
        }
        *self.injection_statuses.write().await = statuses.clone();
        statuses
    }

    pub async fn start(
        config: &CodeyConfig,
        handler: codey_runtime_core::bridge::BridgeHandler,
        account_usage_cache: Arc<crate::account_usage::AccountUsageCaches>,
    ) -> Result<(Self, oneshot::Receiver<CodexExit>)> {
        let mut stage_timings = StartupStageTimings::default();
        if !crate::codex_config::runtime_router_platform_supported() {
            return Err(anyhow::anyhow!(
                crate::codex_config::unsupported_runtime_platform_message()
            ));
        }
        let home = codex_home();
        repair_startup_reserved_providers(home).await;
        let injection_scripts = cdp::prepare_injection_scripts(
            config.local_router_enabled,
            config.slim_codex_pet,
            config.hide_full_access_warning,
            &config.user_scripts,
        );
        let startup_profile = config
            .local_router_enabled
            .then(|| resolve_startup_profile(config))
            .transpose()?;
        stage_timings.mark("startupPreparationMs");
        // apply_runtime_router_config installs the live loopback table before
        // Codex starts, so saved codey_router tasks need no provider rewrite.
        if config.local_router_enabled {
            validate_startup_router_provider(home).await?;
        }
        stage_timings.mark("validateRouterProviderMs");
        let (storage_result, local_router_result) = tokio::join!(
            prepare_startup_storage(home, config, startup_profile.as_ref(), &mut stage_timings,),
            async {
                if config.local_router_enabled {
                    LocalRouter::start_with_usage(config, account_usage_cache)
                        .await
                        .map(Some)
                } else {
                    Ok(None)
                }
            }
        );
        let (storage, startup_catalog, local_router) = match (storage_result, local_router_result) {
            (Ok((storage, startup_catalog)), Ok(local_router)) => {
                (storage, startup_catalog, local_router)
            }
            (Err(error), Ok(local_router)) => {
                stop_local_router_after_failed_start(local_router.as_ref()).await;
                return Err(error);
            }
            (Ok(_), Err(error)) => return Err(error),
            (Err(storage_error), Err(_)) => return Err(storage_error),
        };
        stage_timings.mark("storageCatalogAndRouterMs");
        let legacy_home = home.to_path_buf();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            crate::plugin_marketplace::retire_legacy_computer_use(&legacy_home)
        })
        .await
        .context("清理已退役的旧桌面插件任务异常退出")
        .and_then(|result| result)
        {
            error_log::record_failure(
                "patch_failed",
                "retire_legacy_computer_use",
                format!("{error:#}"),
                serde_json::json!({ "codexHome": home }),
            );
        }
        let prepared_provider_state =
            if let (Some(startup_profile), Some(local_router), Some(startup_catalog)) = (
                startup_profile.as_ref(),
                local_router.as_ref(),
                startup_catalog,
            ) {
                prepare_codex_startup_state(
                    config,
                    startup_profile,
                    home,
                    &local_router.endpoint(),
                    startup_catalog,
                )
                .await
            } else {
                prepare_native_runtime_state(home, config).await
            };
        let PreparedProviderState {
            olem_active,
            olem_startup_error,
            runtime_config,
            runtime_config_overrides,
            context_budgets,
            startup_model_catalog_path,
            startup_used_codey_catalog,
            global_context_budget,
            context_budget_lease_active,
        } = match prepared_provider_state {
            Ok(state) => state,
            Err(error) => {
                stop_local_router_after_failed_start(local_router.as_ref()).await;
                return Err(restore_runtime_config_after_error(
                    home,
                    config.local_router_enabled,
                    error,
                )
                .await);
            }
        };
        stage_timings.mark("providerStateMs");
        let mut patch = match select_startup_debug_port() {
            Ok(patch) => patch,
            Err(error) => {
                stop_local_router_after_failed_start(local_router.as_ref()).await;
                return Err(recovery::after_integration_failure(
                    home,
                    &storage.app_dir,
                    config.local_router_enabled,
                    recovery::recoverable(error),
                )
                .await);
            }
        };
        patch.native_resume_url = local_router
            .as_ref()
            .map(|router| router.native_resume_url.clone());
        stage_timings.mark("startupPatchesMs");
        let recovery_app_dir = storage.app_dir.clone();
        let SpawnedRenderer {
            app_dir,
            spawned,
            child,
            maintenance,
            injected_target,
        } = match spawn_and_inject_runtime(
            home,
            config,
            &handler,
            &injection_scripts,
            storage,
            &patch,
            &runtime_config_overrides,
        )
        .await
        {
            Ok(spawned) => spawned,
            Err(error) => {
                return Err(finish_failed_runtime_start(
                    error,
                    local_router,
                    home,
                    &recovery_app_dir,
                    config.local_router_enabled,
                )
                .await);
            }
        };
        stage_timings.mark("spawnAndInjectMs");
        stage_timings.report();
        let process_id = spawned.process_id;
        #[cfg(windows)]
        let tracked_process_id = spawned
            .startup_process
            .as_ref()
            .map(WindowsStartupProcess::tracked_process_id);
        // 会话内的官方额度数据按启动时的登录身份刷新；记下这个身份，之后
        // 切换默认账号时页面可以区分哪些官方线路已经换了凭据。
        let login_home = home.to_path_buf();
        let has_startup_catalog = startup_model_catalog_path.is_some();
        let (session_official_account_id, active_startup_catalog_path) =
            tokio::task::spawn_blocking(move || {
                let official_id =
                    crate::official_accounts::OfficialAccountStore::read_codex_login(&login_home)
                        .ok()
                        .flatten()
                        .map(|record| record.id);
                let active_path = has_startup_catalog
                    .then(crate::codex_startup_patch::runtime_active_model_catalog_json_path)
                    .filter(|path| path.is_file());
                (official_id, active_path)
            })
            .await
            .ok()
            .unwrap_or((None, None));
        let initial_catalog_pointer_path =
            active_startup_catalog_path.or(startup_model_catalog_path);
        let RuntimeWatchers {
            injection_statuses,
            injection_websocket_url,
            watchdog_shutdown,
            watchdog_task,
            exit_watchdog_shutdown,
            exit_watchdog_task,
            codex_exit,
        } = spawn_runtime_watchers(RuntimeWatcherInputs {
            injected_target,
            debug_port: patch.debug_port,
            handler,
            injection_scripts: injection_scripts.clone(),
            child: child.clone(),
            process_id,
            #[cfg(windows)]
            startup_process: spawned.startup_process,
        });
        Ok((
            Self {
                codex_app_path: app_dir,
                maintenance,
                context_budgets,
                global_context_budget,
                context_budget_lease_active,
                startup_used_codey_catalog,
                has_active_model_catalog: AtomicBool::new(initial_catalog_pointer_path.is_some()),
                active_model_catalog_pointer: Mutex::new(
                    crate::codex_startup_patch::RuntimeModelCatalogPointer {
                        path: initial_catalog_pointer_path
                            .map(|path| path.to_string_lossy().into_owned()),
                        hot_reloaded: false,
                        supports_websockets: None,
                        stream_max_retries: None,
                    },
                ),
                runtime_catalog_sync_enabled: true,
                #[cfg(test)]
                runtime_catalog_test_paths: None,
                context_budget_restart_required: AtomicBool::new(false),
                applied_model_config: RwLock::new(AppliedModelConfig::new(runtime_config.clone())),
                applied_subagent_config: RwLock::new(Arc::new(RuntimeSubagentConfig::from_config(
                    &runtime_config,
                ))),
                subagent_restart_config: RwLock::new(None),
                subagent_route_catalog_installed: runtime_config_overrides
                    .iter()
                    .any(|entry| entry.starts_with("model_catalog_json=")),
                olem_active,
                olem_startup_error,
                applied_config: runtime_config,
                injection_statuses,
                injection_scripts,
                injection_websocket_url,
                child,
                process_id,
                #[cfg(windows)]
                tracked_process_id,
                #[cfg(unix)]
                unix_processes: spawned.unix_processes,
                watchdog_shutdown: Mutex::new(Some(watchdog_shutdown)),
                watchdog_task: Mutex::new(Some(watchdog_task)),
                exit_watchdog_shutdown: Mutex::new(Some(exit_watchdog_shutdown)),
                exit_watchdog_task: Mutex::new(Some(exit_watchdog_task)),
                session_official_account_id: Mutex::new(session_official_account_id),
                local_router,
            },
            codex_exit,
        ))
    }

    fn current_process_id(&self) -> Option<u32> {
        #[cfg(windows)]
        if let Some(tracked) = &self.tracked_process_id {
            return Some(tracked.load(Ordering::Acquire));
        }
        self.process_id
    }

    pub async fn stop(&self) -> Result<()> {
        #[cfg(windows)]
        let renderer_websocket_url = self.injection_websocket_url.read().await.clone();
        self.stop_with_cleanup(
            #[cfg(unix)]
            self.unix_processes.stop(),
            #[cfg(windows)]
            stop_windows_codex_processes(
                &self.codex_app_path,
                self.current_process_id(),
                &renderer_websocket_url,
            ),
            #[cfg(not(any(unix, windows)))]
            async {
                Ok(())
            },
            restore_runtime_config_for_router_mode(
                codex_home(),
                self.applied_config.local_router_enabled,
            ),
        )
        .await
    }

    /// 仅用于主程序最终退出：进程树清理失败后，回收仍由本实例持有的直接子进程。
    /// 此操作不表示后代已全部退出，也不允许提前恢复配置或关闭仍可能被使用的路由。
    pub(crate) async fn reap_owned_child_before_exit(&self) -> Result<()> {
        stop_runtime_watcher(
            &self.exit_watchdog_shutdown,
            &self.exit_watchdog_task,
            "process_watch_failed",
            "stop_codex_exit_watcher_before_final_reap",
            "最终退出前关闭 Codex 退出监听器失败",
        )
        .await;
        process::reap_owned_child_before_exit(&self.child).await
    }

    async fn stop_with_cleanup(
        &self,
        process_stop: impl std::future::Future<Output = Result<()>>,
        config_restore: impl std::future::Future<Output = Result<()>>,
    ) -> Result<()> {
        // A failed stop leaves a live Codex using this bridge, router and config.
        // Keep its watchers too, so the retained runtime can be stopped again.
        if let Err(error) = process_stop.await {
            error_log::record_failure(
                "cleanup_failed",
                "stop_codex_processes",
                format!("{error:#}"),
                serde_json::json!({
                    "appPath": self.codex_app_path,
                    "processId": self.current_process_id(),
                }),
            );
            return Err(error.context("清理 Codex 遗留进程失败"));
        }
        #[cfg(windows)]
        crate::desktop_evidence::pipe::close().await;
        stop_runtime_watcher(
            &self.watchdog_shutdown,
            &self.watchdog_task,
            "injection_watchdog_failed",
            "stop_cdp_watchdog",
            "Codey CDP watchdog 关闭失败",
        )
        .await;
        stop_runtime_watcher(
            &self.exit_watchdog_shutdown,
            &self.exit_watchdog_task,
            "process_watch_failed",
            "stop_codex_exit_watcher",
            "Codex 退出监听器关闭失败",
        )
        .await;
        if let Some(child) = self.child.lock().await.take() {
            reap_child_after_cleanup(child, "reap_child_during_runtime_stop").await;
        }
        config_restore.await.context("恢复 Codex 配置失败")?;
        let local_router_stop = match self.local_router.as_ref() {
            Some(local_router) => local_router.stop().await,
            None => Ok(()),
        };
        if let Err(error) = &local_router_stop {
            error_log::record_failure(
                "cleanup_failed",
                "stop_local_router",
                format!("{error:#}"),
                serde_json::json!({}),
            );
        }
        local_router_stop.context("关闭本地线路路由失败")
    }
}

async fn finish_failed_runtime_start(
    error: anyhow::Error,
    local_router: Option<LocalRouter>,
    home: &std::path::Path,
    app_dir: &std::path::Path,
    local_router_enabled: bool,
) -> anyhow::Error {
    if let Some(cleanup) = PendingRuntimeCleanup::from_error(&error) {
        *cleanup.local_router.lock().await = local_router;
        return error;
    }
    stop_local_router_after_failed_start(local_router.as_ref()).await;
    recovery::after_integration_failure(home, app_dir, local_router_enabled, error).await
}

/// 启动失败时路由已经在监听。直接 Drop 会中止 accept 任务，来不及排空
/// 正在处理的请求，也不会停掉请求日志。
async fn stop_local_router_after_failed_start(local_router: Option<&LocalRouter>) {
    let Some(local_router) = local_router else {
        return;
    };
    if let Err(error) = local_router.stop().await {
        error_log::record_failure(
            "cleanup_failed",
            "stop_local_router_after_startup_failure",
            format!("{error:#}"),
            serde_json::json!({}),
        );
    }
}

fn watchdog_should_reinject(
    counters: &mut InjectionFailureCounters,
    health: InjectionHealth,
) -> bool {
    match health {
        InjectionHealth::Healthy => {
            *counters = InjectionFailureCounters::default();
            false
        }
        InjectionHealth::Unhealthy => {
            counters.unhealthy = counters.unhealthy.saturating_add(1);
            counters.unhealthy >= CDP_WATCHDOG_FAILURE_THRESHOLD
        }
        InjectionHealth::Inconclusive => {
            counters.inconclusive = counters.inconclusive.saturating_add(1);
            counters.inconclusive >= CDP_WATCHDOG_INCONCLUSIVE_LIMIT
        }
        InjectionHealth::Unresponsive => {
            counters.unresponsive = counters.unresponsive.saturating_add(1);
            counters.unresponsive >= CDP_WATCHDOG_UNRESPONSIVE_THRESHOLD
        }
        InjectionHealth::BridgeClosed | InjectionHealth::TargetUnavailable => {
            *counters = InjectionFailureCounters::default();
            true
        }
    }
}

fn session_maintenance_summary(
    index_cleanup: &Result<SessionIndexCleanupReport>,
) -> SessionMaintenanceSummary {
    let pruned_entries = match index_cleanup {
        Ok(report) => report.pruned_entries,
        Err(_) => 0,
    };
    let has_errors = index_cleanup.is_err();
    let status = if has_errors { "error" } else { "ready" };
    SessionMaintenanceSummary {
        status: status.to_string(),
        files_fixed: 0,
        sqlite_rows_updated: 0,
        ghost_tasks_pruned: pruned_entries,
    }
}

#[cfg(test)]
mod maintenance_status_tests;

pub async fn restore_previous_runtime_state(
    home: &std::path::Path,
    local_router_enabled: bool,
) -> Result<()> {
    restore_runtime_config_for_router_mode(home, local_router_enabled).await
}

pub async fn prepare_persistent_router_resume_shim(home: &std::path::Path) -> Result<()> {
    let home = home.to_path_buf();
    tokio::task::spawn_blocking(move || prepare_persistent_router_resume_shim_blocking(&home))
        .await
        .context("写入 codey_router 恢复兼容桩任务异常退出")?
}

fn prepare_persistent_router_resume_shim_blocking(home: &std::path::Path) -> Result<()> {
    let result = prepare_codex_router_resume_shim(home)
        .map(|_| ())
        .context("写入 codey_router 恢复兼容桩失败");
    if let Err(error) = &result {
        error_log::record_failure(
            "patch_failed",
            "prepare_persistent_router_resume_shim",
            format!("{error:#}"),
            serde_json::json!({
                "codexHome": home,
            }),
        );
    }
    result
}

async fn restore_runtime_config_for_router_mode(
    home: &std::path::Path,
    local_router_enabled: bool,
) -> Result<()> {
    let home = home.to_path_buf();
    tokio::task::spawn_blocking(move || {
        restore_runtime_config_for_router_mode_blocking(&home, local_router_enabled)
    })
    .await
    .context("恢复 Codey 运行时配置任务异常退出")?
}

fn restore_runtime_config_for_router_mode_blocking(
    home: &std::path::Path,
    local_router_enabled: bool,
) -> Result<()> {
    let result = restore_codex_runtime_config_for_router_mode(home, local_router_enabled)
        .map(|_| ())
        .context("恢复 Codex 配置失败");
    if let Err(error) = &result {
        error_log::record_failure(
            "restore_failed",
            "restore_runtime_config",
            format!("{error:#}"),
            serde_json::json!({
                "codexHome": home,
                "localRouterEnabled": local_router_enabled,
            }),
        );
    }
    result
}

async fn restore_runtime_config_after_error(
    home: &std::path::Path,
    local_router_enabled: bool,
    error: anyhow::Error,
) -> anyhow::Error {
    if PendingRuntimeCleanup::from_error(&error).is_some() {
        return error;
    }
    match restore_runtime_config_for_router_mode(home, local_router_enabled).await {
        Ok(()) => error,
        Err(restore_error) => {
            anyhow::anyhow!("{error:#}；启动失败后恢复临时 Codex 配置也失败：{restore_error:#}")
        }
    }
}

#[test]
fn model_context_explicit_official_budget_requires_generated_catalog() {
    assert!(!should_install_codey_model_catalog(true, true, false));
    assert!(should_install_codey_model_catalog(true, true, true));
    assert!(!should_install_codey_model_catalog(true, false, true));
    assert!(should_install_codey_model_catalog(false, true, false));
}

#[cfg(test)]
mod gpu_launch_argument_tests;

#[cfg(test)]
mod subagent_model_tests;

#[cfg(test)]
mod model_delivery_test_support;

#[cfg(test)]
mod watchdog_recovery_tests;

#[cfg(all(test, unix))]
mod tests;
