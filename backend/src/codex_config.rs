use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

use anyhow::{Context, Result, bail};
use codey_runtime_core::config_manager::ConfigManager;
use serde::{Deserialize, Serialize};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, TableLike, Value, value};

use crate::codex_config_guidance::{
    CODEY_FASTCTX_GUIDANCE, ROOT_AGENT_MULTI_AGENT_MODE_HINT, SUBAGENT_TASK_BOUNDARY_GUARD,
    append_root_agent_collaboration_usage_hint, remove_codey_fastctx_guidance,
    root_agent_collaboration_usage_hint, subagent_source_config,
};
use crate::config::{
    CodeyConfig, SUBAGENT_REASONING_EFFORTS, SUBAGENT_ROLE_DEFAULT, SUBAGENT_ROLE_IDS,
    SubagentRoleConfig, default_config_path,
};
#[cfg(test)]
use crate::config::{DEFAULT_SUBAGENT_MODEL, DEFAULT_SUBAGENT_REASONING_EFFORT};
use crate::fs_util::timestamp_millis;
use crate::local_router::{self, RuntimeRouterEndpoint};

mod context_budget;
pub(crate) use context_budget::GlobalContextBudget;
mod fastctx;
mod fs_io;
mod repair;
mod runtime_role_transaction;

pub(crate) use repair::{ConfigRepairFailure, repair_codex_config};

use fastctx::{
    apply_fastctx_guidance_to_table, arguments_have_codey_fastctx_marker,
    disable_fast_context_tools, enable_fast_context_tools, fast_context_tools_status_from_document,
    remove_guidance_from_table,
};
#[cfg(test)]
use fastctx::{configured_user_fastctx_server_id, direct_only_tool_namespaces, mcp_server_exists};
use fs_io::{
    atomic_write, create_private_dir_all, read_optional, remove_optional, write_private_file,
};
use runtime_role_transaction::refresh_runtime_subagent_roles_at;

pub const CHATGPT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
pub(crate) const BUILTIN_OPENAI_PROVIDER_ID: &str = "openai";
/// Codex 自带这些 Provider，`model_providers` 里出现同名表会让 Codex 在加载
/// 配置阶段直接退出；启动前需要先改名再放行。
pub(crate) const RESERVED_BUILTIN_PROVIDER_IDS: &[&str] = &[
    BUILTIN_OPENAI_PROVIDER_ID,
    "ollama",
    "lmstudio",
    "amazon-bedrock",
];
const RESERVED_PROVIDER_RENAME_SUFFIX: &str = "-custom";
const LOCAL_ROUTER_PROVIDER_NAME: &str = "Codey Local Router";
const CODEY_FASTCTX_SERVER_ID: &str = "codey_fastctx";
const CODEY_FASTCTX_NAMESPACE: &str = "mcp__codey_fastctx";
const CODEY_FASTCTX_ARG_MARKER: &str = "--codey-fastctx-mcp";
const CODEY_FASTCTX_HOST_TOKEN_LIMIT: i64 = 60_000;
const CODEY_FASTCTX_TOKEN_BUDGET: usize = 54_000;
const CODEY_FASTCTX_GREP_TOKEN_BUDGET: usize = 10_800;
const CODEY_FASTCTX_GLOB_TOKEN_BUDGET: usize = 5_400;
const CODEY_FASTCTX_STARTUP_TIMEOUT_SECONDS: i64 = 120;
const CODEY_FASTCTX_TOOL_TIMEOUT_SECONDS: i64 = 300;
const DEFAULT_SUBAGENT_MAX_CONCURRENCY: i64 = 2;
const APPLIED_HOOKS_JSON_FILE: &str = "applied-hooks.json";
const CODEY_CONSTRAINTS_DIR: &str = "codex-constraints";
const CODEY_RETIRED_ROOT_INSTRUCTIONS_FILE: &str = "root-instructions.md";
const CODEY_FASTCTX_INSTRUCTIONS_FILE: &str = "fastctx-instructions.md";
const CODEY_COLLABORATION_HINT_FILE: &str = "collaboration-hint.md";
const CODEY_SUBAGENT_SOURCE_FILE: &str = "subagent.toml";
const CODEY_RUNTIME_DEFAULT_AGENT_FILE: &str = "runtime/default-agent.toml";
const CODEY_SUBAGENT_SOURCES_DIR: &str = "agents";
const CODEY_RUNTIME_AGENTS_DIR: &str = "runtime/agents";
const CODEY_HOOKS_DESCRIPTION: &str = "Codey runtime routing and coordination hooks.";
const CODEY_RUNTIME_CONFIG_LOCK_FILE: &str = "codex-runtime-config.lock";
const RUNTIME_CONFIG_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const RUNTIME_CONFIG_LOCK_RETRY: Duration = Duration::from_millis(10);
const RUNTIME_AGENT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeConfigLease {
    backup_dir: PathBuf,
    #[serde(default = "lease_default_true")]
    local_router_applied: bool,
    #[serde(default)]
    remote_compaction_models: HashSet<String>,
    #[serde(default)]
    fastctx_command: Option<PathBuf>,
    #[serde(default)]
    subagent_optimization_applied: bool,
    #[serde(default)]
    subagent_model: String,
    #[serde(default)]
    subagent_reasoning_effort: String,
    #[serde(default)]
    subagent_roles: BTreeMap<String, SubagentRoleConfig>,
    #[serde(default)]
    registered_subagent_roles: Vec<String>,
    #[serde(default)]
    runtime_home: PathBuf,
    #[serde(default)]
    runtime_agent_schema_version: u32,
    #[serde(default)]
    runtime_agent_hashes: BTreeMap<String, String>,
    #[serde(default)]
    runtime_hooks_applied: bool,
    #[serde(default)]
    original_hooks_file_exists: bool,
    #[serde(default)]
    context_budget: Option<context_budget::ContextBudgetLease>,
}

fn lease_default_true() -> bool {
    true
}

pub fn codex_home() -> &'static Path {
    static CODEX_HOME: OnceLock<PathBuf> = OnceLock::new();
    CODEX_HOME
        .get_or_init(codey_runtime_core::default_codex_home_dir)
        .as_path()
}

fn read_codex_config(path: &Path) -> Result<Option<Vec<u8>>> {
    let snapshot = ConfigManager::new(path).load()?;
    Ok(snapshot.exists().then(|| snapshot.raw().to_vec()))
}

/// Parsed view of `config.toml` for read-only probes. Reuses the document that
/// `ConfigManager` already parsed instead of re-parsing the raw bytes.
fn read_codex_config_document(path: &Path) -> Result<DocumentMut> {
    let snapshot = ConfigManager::new(path).load()?;
    Ok(if snapshot.exists() {
        snapshot.document().clone()
    } else {
        DocumentMut::new()
    })
}

fn load_or_create_codex_config(
    path: &Path,
) -> Result<std::sync::Arc<codey_runtime_core::config_manager::ConfigSnapshot>> {
    let manager = ConfigManager::new(path);
    let snapshot = manager.load()?;
    if snapshot.exists() {
        return Ok(snapshot);
    }
    manager.replace_text(
        Some(snapshot.revision()),
        "",
        "create empty Codex config.toml for desktop compatibility",
        "codex_config.load_or_create_codex_config",
    )
}

fn codex_config_matches(path: &Path, expected: Option<&[u8]>) -> Result<bool> {
    Ok(read_codex_config(path)?.as_deref() == expected)
}

fn lease_marker_path() -> PathBuf {
    default_config_path().with_file_name("codex-lease.json")
}

struct RuntimeConfigLock {
    file: fs::File,
}

impl RuntimeConfigLock {
    fn acquire(marker: &Path) -> Result<Self> {
        Self::acquire_with_timeout(marker, RUNTIME_CONFIG_LOCK_TIMEOUT)
    }

    fn acquire_with_timeout(marker: &Path, timeout: Duration) -> Result<Self> {
        let parent = marker
            .parent()
            .expect("runtime config marker paths must include a file name");
        create_private_dir_all(parent)?;
        let lock_path = parent.join(CODEY_RUNTIME_CONFIG_LOCK_FILE);
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(&lock_path).with_context(|| {
            format!("打开 Codey Codex 运行时配置锁失败：{}", lock_path.display())
        })?;
        crate::fs_util::acquire_exclusive_lock_with_timeout(
            &file,
            &lock_path,
            timeout,
            RUNTIME_CONFIG_LOCK_RETRY,
            || {
                format!(
                    "等待 Codey Codex 运行时配置锁超过 {} 毫秒：{}",
                    timeout.as_millis(),
                    lock_path.display()
                )
            },
            || format!("获取 Codey Codex 运行时配置锁失败：{}", lock_path.display()),
        )?;
        Ok(Self { file })
    }
}

impl Drop for RuntimeConfigLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub(crate) struct RuntimeRouterConfigOptions<'a> {
    pub local_router: Option<&'a RuntimeRouterEndpoint>,
    pub remote_compaction_models: Option<&'a [String]>,
    pub use_official_catalog: bool,
    pub model_contexts: Option<&'a BTreeMap<String, crate::config::ModelContextConfig>>,
    pub required_catalog_models: &'a crate::model_catalog::RequiredCatalogModels,
    pub default_model: Option<&'a str>,
    pub fast_context_tools: bool,
    pub subagent_optimization: bool,
    pub subagent_model: &'a str,
    pub subagent_reasoning_effort: &'a str,
    pub subagent_roles: Option<&'a BTreeMap<String, SubagentRoleConfig>>,
    pub scope_guard: bool,
    pub stream_max_retries: u32,
}

#[derive(Debug)]
pub(crate) struct AppliedRuntimeRouterConfig {
    pub runtime_config_overrides: Vec<String>,
    pub fast_context_tools_active: bool,
    pub model_catalog_path: Option<PathBuf>,
    pub global_context_budget: GlobalContextBudget,
    pub context_budget_lease_active: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FastContextToolsStatus {
    pub user_configured: bool,
    pub detection_failed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
}

struct RouterApplyOptions<'a> {
    local_router: Option<&'a RuntimeRouterEndpoint>,
    remote_compaction_models: Option<&'a [String]>,
    stream_max_retries: u32,
    use_official_catalog: bool,
    model_contexts: Option<&'a BTreeMap<String, crate::config::ModelContextConfig>>,
    required_catalog_models: &'a crate::model_catalog::RequiredCatalogModels,
    default_model: Option<&'a str>,
    fastctx_command: Option<&'a Path>,
    subagent_optimization: bool,
    subagent_model: &'a str,
    subagent_reasoning_effort: &'a str,
    subagent_roles: Option<&'a BTreeMap<String, SubagentRoleConfig>>,
    scope_guard: bool,
    marker: &'a Path,
    backup_root: &'a Path,
}

#[derive(Clone, Debug)]
struct RuntimeAgentRegistration {
    role: String,
    description: String,
    config_file: PathBuf,
    content_sha256: String,
}

#[derive(Clone, Debug)]
struct RuntimeAgentPlan {
    registration: RuntimeAgentRegistration,
    contents: Vec<u8>,
}

pub(crate) fn runtime_router_platform_supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

pub(crate) fn unsupported_runtime_platform_message() -> &'static str {
    "当前平台尚不能把 Codey Provider 配置限定到单次 Codex 进程；为避免修改用户 config.toml，已取消启动"
}

pub(crate) fn apply_runtime_router_config(
    home: &Path,
    options: RuntimeRouterConfigOptions<'_>,
) -> Result<AppliedRuntimeRouterConfig> {
    let marker = lease_marker_path();
    let _runtime_config_lock = RuntimeConfigLock::acquire(&marker)?;
    let backup_root = marker.with_file_name("codex-backups");
    let fastctx_command = resolve_fastctx_command(options.fast_context_tools);
    let use_official_catalog = options.use_official_catalog;
    let default_model = options.default_model;
    // The startup patch supplies the runtime gate that makes these generated
    // roles safe. Never install the coupled role/prompt/hook configuration on
    // a platform where that patch is not available.
    let subagent_optimization =
        options.subagent_optimization && cfg!(any(windows, target_os = "macos"));
    if !runtime_router_platform_supported() {
        bail!(unsupported_runtime_platform_message());
    }
    // Most runtime values stay command-local `-c` overlays. Codex Desktop still
    // looks up a thread's saved `model_provider` from disk, so persist only the
    // live loopback `codey_router` table after the isolated overlay is ready.
    let applied = apply_isolated_runtime_router_config(
        home,
        RouterApplyOptions {
            local_router: options.local_router,
            remote_compaction_models: options.remote_compaction_models,
            stream_max_retries: options.stream_max_retries,
            use_official_catalog,
            model_contexts: options.model_contexts,
            required_catalog_models: options.required_catalog_models,
            default_model,
            fastctx_command: fastctx_command.as_deref(),
            subagent_optimization,
            subagent_model: options.subagent_model,
            subagent_reasoning_effort: options.subagent_reasoning_effort,
            subagent_roles: options.subagent_roles,
            scope_guard: options.scope_guard,
            marker: &marker,
            backup_root: &backup_root,
        },
    )?;
    if let Some(local_router) = options.local_router {
        persist_runtime_router_disk_provider_or_rollback(home, &marker, local_router)?;
    }
    crate::subagent_gate::spawn_stale_session_state_sweep(home);
    Ok(applied)
}

fn persist_runtime_router_disk_provider_or_rollback(
    home: &Path,
    marker: &Path,
    endpoint: &RuntimeRouterEndpoint,
) -> Result<()> {
    if let Err(error) = prepare_runtime_router_disk_provider_at(home, endpoint) {
        return match restore_runtime_config_at(home, marker, true) {
            Ok(_) => Err(error).context("写入运行时 codey_router 磁盘表失败，已回滚隔离运行配置"),
            Err(rollback_error) => anyhow::bail!(
                "写入运行时 codey_router 磁盘表失败：{error:#}；回滚隔离运行配置也失败：{rollback_error:#}"
            ),
        };
    }
    Ok(())
}

const FASTCTX_SERVER_BINARY: &str = if cfg!(windows) {
    "codey-fastctx.exe"
} else {
    "codey-fastctx"
};

/// FastCtx 以 sidecar 程序随 Codey 一起分发，主程序因此不携带内嵌分词器
/// 常量。启用了 FastCtx 但 sidecar 缺失时降级为本次不注册该工具：损失的是
/// 可选增强，而中止启动会让 Codex 完全用不了；缺失会记入错误日志便于定位
/// 打包问题。
fn resolve_fastctx_command(fast_context_tools: bool) -> Option<PathBuf> {
    if !fast_context_tools {
        return None;
    }
    match fastctx_server_command() {
        Ok(command) => Some(command),
        Err(error) => {
            eprintln!("Codey 本次未启用 FastCtx：{error:#}");
            crate::error_log::record_failure(
                "fastctx_sidecar_missing",
                "resolve_fastctx_command",
                format!("{error:#}"),
                serde_json::json!({}),
            );
            None
        }
    }
}

fn fastctx_server_command() -> Result<PathBuf> {
    let current = std::env::current_exe().context("定位 Codey FastCtx 服务失败")?;
    current
        .parent()
        .map(|dir| dir.join(FASTCTX_SERVER_BINARY))
        .filter(|path| path.is_file())
        .ok_or_else(|| {
            anyhow::anyhow!("未在 Codey 程序目录找到 FastCtx 服务程序 {FASTCTX_SERVER_BINARY}")
        })
}

fn apply_isolated_runtime_router_config(
    home: &Path,
    options: RouterApplyOptions<'_>,
) -> Result<AppliedRuntimeRouterConfig> {
    let RouterApplyOptions {
        local_router,
        remote_compaction_models,
        stream_max_retries,
        use_official_catalog,
        model_contexts,
        required_catalog_models,
        default_model,
        fastctx_command,
        subagent_optimization,
        subagent_model,
        subagent_reasoning_effort,
        subagent_roles,
        scope_guard,
        marker,
        backup_root,
    } = options;
    fs::create_dir_all(home)?;
    let config_path = home.join("config.toml");
    let hooks_path = home.join("hooks.json");
    let (original_config, persistent) = if local_router.is_some() {
        let snapshot = load_or_create_codex_config(&config_path)?;
        (Some(snapshot.raw().to_vec()), snapshot.document().clone())
    } else {
        let snapshot = ConfigManager::new(&config_path).load()?;
        if snapshot.exists() {
            (Some(snapshot.raw().to_vec()), snapshot.document().clone())
        } else {
            (None, DocumentMut::new())
        }
    };
    if local_router.is_some() && user_owned_router_provider_occupies_id(&persistent) {
        anyhow::bail!(
            "Codex config.toml 已占用 Codey 内部 Provider ID「{}」；请先重命名该自定义 Provider",
            local_router::OWNED_ROUTER_PROVIDER_IDS.join("、")
        );
    }
    // Codex resolves this path from the app-server working directory, which is
    // `/` for the packaged macOS app, rather than from CODEX_HOME.
    let model_catalog_path =
        use_official_catalog.then(|| home.join(crate::model_catalog::relative_path()));
    let remote_compaction_models = local_router.map(|_| {
        remote_compaction_models
            .map(|models| {
                models
                    .iter()
                    .map(|model| crate::model_id::key(model))
                    .collect()
            })
            .unwrap_or_else(|| {
                model_catalog_path
                    .as_deref()
                    .map(crate::model_catalog::remote_compaction_models_from_catalog)
                    .unwrap_or_default()
            })
    });
    let mut effective_document = persistent.clone();
    patch_document_with_fastctx_mode(
        &mut effective_document,
        RouterPatchOptions {
            config_path: &config_path,
            model_catalog_path: model_catalog_path.as_deref(),
            default_model,
            fastctx_command,
            subagent_optimization,
            subagent_model,
            subagent_reasoning_effort,
            scope_guard,
            local_router,
        },
    )?;
    if use_official_catalog {
        update_model_catalog_reference(
            &mut effective_document,
            &config_path,
            model_catalog_path.as_deref(),
        );
    }
    let fastctx_namespace = effective_document
        .get("mcp_servers")
        .and_then(Item::as_table)
        .and_then(|servers| servers.get(CODEY_FASTCTX_SERVER_ID))
        .and_then(Item::as_table)
        .is_some_and(fastctx_table_server_is_codey_owned)
        .then_some(CODEY_FASTCTX_NAMESPACE);

    let constraints_dir = marker.with_file_name(CODEY_CONSTRAINTS_DIR);
    create_private_dir_all(&constraints_dir)?;
    let fastctx_instructions = if fastctx_namespace.is_some() {
        rebuild_constraint_file(
            &constraints_dir.join(CODEY_FASTCTX_INSTRUCTIONS_FILE),
            CODEY_FASTCTX_GUIDANCE,
        )?;
        Some(CODEY_FASTCTX_GUIDANCE.to_string())
    } else {
        None
    };
    let runtime_roles =
        runtime_subagent_roles(subagent_roles, subagent_model, subagent_reasoning_effort);
    let registered_subagent_roles = if subagent_optimization {
        SUBAGENT_ROLE_IDS
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    // Desktop replaces config `developer_instructions` with its own per-thread
    // text, so root guidance travels only in the multi-agent hints.
    crate::fs_util::remove_file_if_exists(
        &constraints_dir.join(CODEY_RETIRED_ROOT_INSTRUCTIONS_FILE),
    )?;
    let (collaboration_hint, runtime_agents) = if subagent_optimization {
        // Every file under `codex-constraints/` is Codey's own asset and is
        // rewritten from the current definitions; nothing there needs an
        // upgrade path. Only text injected into Codex's `config.toml` keeps
        // migration lists, because that file belongs to the user.
        let collaboration_hint = root_agent_collaboration_usage_hint();
        rebuild_constraint_file(
            &constraints_dir.join(CODEY_COLLABORATION_HINT_FILE),
            &collaboration_hint,
        )?;
        let registration_roles = runtime_registration_roles(
            &runtime_roles,
            &registered_subagent_roles,
            subagent_model,
            subagent_reasoning_effort,
        )?;
        let runtime_agents = prepare_runtime_agent_files(
            &constraints_dir,
            &registration_roles,
            fastctx_instructions.as_deref(),
            remote_compaction_models.as_ref(),
        )?;
        (Some(collaboration_hint), runtime_agents)
    } else {
        (None, Vec::new())
    };
    apply_isolated_prompt_sources(
        &mut effective_document,
        fastctx_instructions.as_deref(),
        collaboration_hint.as_deref(),
    )?;

    let runtime_hooks_enabled = subagent_optimization || fastctx_namespace.is_some() || scope_guard;
    let original_hooks = if runtime_hooks_enabled {
        read_optional(&hooks_path)?
    } else {
        None
    };
    let subagent_hook_commands = subagent_optimization
        .then(crate::subagent_gate::hook_commands)
        .transpose()?;
    let combined_hook_commands = (subagent_optimization && fastctx_namespace.is_some())
        .then(|| {
            crate::subagent_gate::hook_commands_for(crate::subagent_gate::COMBINED_HOOK_ARGUMENT)
        })
        .transpose()?;
    let fastctx_hook_commands = (fastctx_namespace.is_some() && !subagent_optimization)
        .then(|| crate::subagent_gate::hook_commands_for(crate::fastctx_route_gate::HOOK_ARGUMENT))
        .transpose()?;
    let scope_guard_hook_commands = scope_guard
        .then(|| crate::subagent_gate::hook_commands_for(crate::scope_guard::HOOK_ARGUMENT))
        .transpose()?;
    let (updated_hooks, hook_trust_entries) = if runtime_hooks_enabled {
        let RuntimeHooksFile {
            contents,
            trust_entries,
        } = build_runtime_hooks_file(
            original_hooks.as_deref(),
            &hooks_path,
            subagent_hook_commands.as_ref(),
            fastctx_hook_commands.as_ref(),
            combined_hook_commands.as_ref(),
            scope_guard_hook_commands.as_ref(),
        )?;
        (Some(contents), trust_entries)
    } else {
        (None, Vec::new())
    };
    let no_requirements = Default::default();
    if let Some(path) = resolved_runtime_model_catalog_path(
        &effective_document,
        home,
        local_router.and(model_contexts),
        if local_router.is_some() && use_official_catalog {
            required_catalog_models
        } else {
            &no_requirements
        },
    )? {
        effective_document["model_catalog_json"] = value(path.to_string_lossy().into_owned());
    }
    let context_budget = context_budget::prepare(
        home,
        &persistent,
        &mut effective_document,
        local_router.and(model_contexts),
    )?;
    let runtime_config_overrides = build_isolated_runtime_overrides(
        &effective_document,
        &runtime_agents,
        fastctx_namespace,
        local_router.map(|_| local_router::ROUTER_PROVIDER_ID),
        &hook_trust_entries,
        scope_guard,
        stream_max_retries,
    )?;

    create_private_dir_all(backup_root)?;
    prune_stale_backup_dirs(backup_root, marker);
    let backup_dir = backup_root.join(format!("{}-{}", timestamp_millis(), std::process::id()));
    create_private_dir_all(&backup_dir)?;
    if let Some(bytes) = original_hooks.as_deref() {
        write_private_file(&backup_dir.join("hooks.json"), bytes)?;
    }
    if let Some(bytes) = updated_hooks.as_deref() {
        write_private_file(&backup_dir.join(APPLIED_HOOKS_JSON_FILE), bytes)?;
    }
    let runtime_agent_hashes = runtime_agent_hashes(&runtime_agents);

    let state = RuntimeConfigLease {
        backup_dir: backup_dir.clone(),
        local_router_applied: local_router.is_some(),
        remote_compaction_models: remote_compaction_models.unwrap_or_default(),
        fastctx_command: fastctx_command.map(Path::to_path_buf),
        subagent_optimization_applied: subagent_optimization,
        subagent_model: subagent_model.to_string(),
        subagent_reasoning_effort: subagent_reasoning_effort.to_string(),
        subagent_roles: runtime_roles,
        registered_subagent_roles,
        runtime_home: home.to_path_buf(),
        runtime_agent_schema_version: if subagent_optimization {
            RUNTIME_AGENT_SCHEMA_VERSION
        } else {
            0
        },
        runtime_agent_hashes,
        runtime_hooks_applied: updated_hooks.is_some(),
        original_hooks_file_exists: original_hooks.is_some(),
        context_budget,
    };
    if let Err(error) = write_lease(marker, &state) {
        let _ = fs::remove_dir_all(&backup_dir);
        return Err(error);
    }

    let inputs_unchanged = codex_config_matches(&config_path, original_config.as_deref())?
        && (!runtime_hooks_enabled
            || optional_file_matches(&hooks_path, original_hooks.as_deref())?);
    if !inputs_unchanged {
        discard_runtime_lease(home, marker, &backup_dir).with_context(|| {
            "Codex 配置在 Codey 保存隔离约束快照后发生变化；取消启动时清理租约失败，恢复备份已保留"
        })?;
        bail!("Codex 配置在 Codey 保存隔离约束快照后发生变化；已取消本次启动");
    }

    if let Some(budget) = &state.context_budget
        && let Err(error) = budget.apply(home, original_config.as_deref().unwrap_or_default())
    {
        rollback_isolated_runtime_config(home, marker, &state)
            .context("应用上下文配置失败，恢复租约也失败")?;
        return Err(error);
    }

    if let Some(updated_hooks) = updated_hooks.as_deref()
        && let Err(write_error) =
            atomic_write(&hooks_path, updated_hooks).context("写入 Codey 独立 Hook 文件失败")
    {
        match rollback_isolated_runtime_config(home, marker, &state) {
            Ok(()) => {
                let _ = fs::remove_dir_all(&backup_dir);
                return Err(write_error);
            }
            Err(rollback_error) => {
                anyhow::bail!("{write_error:#}；清理隔离运行时租约也失败：{rollback_error:#}");
            }
        }
    }

    let policy_result = if subagent_optimization {
        crate::subagent_gate::commit_runtime_subagent_policy(
            home,
            &state.subagent_roles,
            &state.runtime_agent_hashes,
        )
    } else {
        crate::subagent_gate::clear_runtime_subagent_policy(home)
    };
    if let Err(policy_error) = policy_result {
        match rollback_isolated_runtime_config(home, marker, &state) {
            Ok(()) => {
                let _ = fs::remove_dir_all(&backup_dir);
                return Err(policy_error)
                    .context("提交 Codey 子代理运行时策略失败，已回滚隔离运行配置");
            }
            Err(rollback_error) => {
                anyhow::bail!(
                    "提交 Codey 子代理运行时策略失败：{policy_error:#}；清理隔离运行配置也失败：{rollback_error:#}"
                );
            }
        }
    }

    Ok(AppliedRuntimeRouterConfig {
        runtime_config_overrides,
        fast_context_tools_active: fastctx_command.is_some(),
        model_catalog_path: resolved_model_catalog_path(&effective_document, home),
        global_context_budget: GlobalContextBudget::from_document(&persistent),
        context_budget_lease_active: state.context_budget.is_some(),
    })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn apply_isolated_test_runtime_config(
    home: &Path,
    use_official_catalog: bool,
    fastctx_command: Option<&Path>,
    subagent_optimization: bool,
    subagent_model: &str,
    subagent_reasoning_effort: &str,
    subagent_roles: Option<&BTreeMap<String, SubagentRoleConfig>>,
    marker: &Path,
    backup_root: &Path,
) -> Result<AppliedRuntimeRouterConfig> {
    apply_isolated_runtime_router_config(
        home,
        RouterApplyOptions {
            local_router: Some(test_runtime_router_endpoint()),
            remote_compaction_models: None,
            stream_max_retries: 5,
            use_official_catalog,
            model_contexts: None,
            required_catalog_models: &Default::default(),
            default_model: None,
            fastctx_command,
            subagent_optimization,
            subagent_model,
            subagent_reasoning_effort,
            subagent_roles,
            scope_guard: false,
            marker,
            backup_root,
        },
    )
}

/// Rewrite a file under `codex-constraints/` from the current definition.
///
/// These files are Codey's own runtime assets: nothing outside this module
/// writes them, and no user-facing surface exposes them for editing. Comparing
/// against historical text only invited drift, so the content is simply
/// regenerated. An identical file is left untouched to keep its mtime stable.
fn rebuild_constraint_file(path: &Path, contents: &str) -> Result<()> {
    if read_optional(path)?.is_some_and(|existing| existing == contents.as_bytes()) {
        return Ok(());
    }
    write_private_file(path, contents.as_bytes())
}

fn runtime_subagent_roles(
    configured: Option<&BTreeMap<String, SubagentRoleConfig>>,
    legacy_model: &str,
    legacy_reasoning_effort: &str,
) -> BTreeMap<String, SubagentRoleConfig> {
    let fallback = configured
        .and_then(|roles| roles.get(SUBAGENT_ROLE_DEFAULT))
        .cloned()
        .unwrap_or_else(|| SubagentRoleConfig::new(legacy_model, legacy_reasoning_effort));
    SUBAGENT_ROLE_IDS
        .into_iter()
        .filter_map(|role| {
            let selection = configured
                .and_then(|roles| roles.get(role))
                .cloned()
                .unwrap_or_else(|| fallback.clone());
            selection.enabled.then(|| (role.to_string(), selection))
        })
        .collect()
}

// 注册集合在启动时固定；停用角色使用有效的默认配置占位，派发权限由策略控制。
fn runtime_registration_roles(
    enabled_roles: &BTreeMap<String, SubagentRoleConfig>,
    registered_roles: &[String],
    legacy_model: &str,
    legacy_reasoning_effort: &str,
) -> Result<BTreeMap<String, SubagentRoleConfig>> {
    // A Codex instance launched by an earlier release still holds retired role
    // names; it needs a restart rather than a rewrite of files it registered.
    let registered_retired_role = registered_roles
        .iter()
        .any(|role| !SUBAGENT_ROLE_IDS.contains(&role.as_str()));
    if registered_retired_role
        || enabled_roles
            .keys()
            .any(|role| !registered_roles.contains(role))
    {
        return Err(SubagentRoleRegistrationChanged.into());
    }
    let fallback = enabled_roles
        .get(SUBAGENT_ROLE_DEFAULT)
        .or_else(|| enabled_roles.values().next())
        .cloned()
        .unwrap_or_else(|| SubagentRoleConfig::new(legacy_model, legacy_reasoning_effort));
    Ok(registered_roles
        .iter()
        .map(|role| {
            let selection = enabled_roles.get(role).unwrap_or(&fallback).clone();
            (role.clone(), selection)
        })
        .collect())
}

fn registered_roles_for_lease(state: &RuntimeConfigLease) -> Vec<String> {
    if state.registered_subagent_roles.is_empty() {
        // 旧租约只注册当时启用的角色，不能把新增文件视为已在 Codex 注册。
        state.subagent_roles.keys().cloned().collect()
    } else {
        state.registered_subagent_roles.clone()
    }
}

fn prepare_runtime_agent_files(
    constraints_dir: &Path,
    roles: &BTreeMap<String, SubagentRoleConfig>,
    fastctx_instructions: Option<&str>,
    remote_compaction_models: Option<&HashSet<String>>,
) -> Result<Vec<RuntimeAgentRegistration>> {
    let plans = plan_runtime_agent_files(
        constraints_dir,
        roles,
        fastctx_instructions,
        remote_compaction_models,
    )?;
    let mut registrations = Vec::with_capacity(plans.len());
    for plan in plans {
        if let Some(parent) = plan.registration.config_file.parent() {
            create_private_dir_all(parent)?;
        }
        atomic_write(&plan.registration.config_file, &plan.contents)?;
        registrations.push(plan.registration);
    }
    remove_unplanned_runtime_agent_files(constraints_dir, &registrations)?;
    Ok(registrations)
}

fn remove_unplanned_runtime_agent_files(
    constraints_dir: &Path,
    registrations: &[RuntimeAgentRegistration],
) -> Result<()> {
    let active_roles = registrations
        .iter()
        .map(|registration| registration.role.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for role in crate::config::owned_subagent_role_ids() {
        if active_roles.contains(role) {
            continue;
        }
        let mut paths = vec![runtime_agent_path(constraints_dir, role)];
        if !SUBAGENT_ROLE_IDS.contains(&role) {
            // Retired roles also leave a generated source template behind.
            paths.push(
                constraints_dir
                    .join(CODEY_SUBAGENT_SOURCES_DIR)
                    .join(format!("{role}.toml")),
            );
        }
        for path in paths {
            remove_runtime_agent_file(&path)?;
        }
    }
    Ok(())
}

fn remove_runtime_agent_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "清理已停用的 Codey 子代理运行时文件失败：{}",
                path.display()
            )
        }),
    }
}

fn plan_runtime_agent_files(
    constraints_dir: &Path,
    roles: &BTreeMap<String, SubagentRoleConfig>,
    fastctx_instructions: Option<&str>,
    remote_compaction_models: Option<&HashSet<String>>,
) -> Result<Vec<RuntimeAgentPlan>> {
    // 第一步（纯内存零副作用预检）：所有角色模板解析、模型与思考深度校验必须 100% 通过后
    // 才允许创建目录或写盘，彻底消灭“名叫预检却已落盘半截文件”的副作用。
    let mut prepared = Vec::with_capacity(roles.len());
    for role in SUBAGENT_ROLE_IDS {
        let Some(selection) = roles.get(role) else {
            continue;
        };
        let source = subagent_source_config(role)
            .with_context(|| format!("缺少 Codey 子代理约束模板：{role}"))?;
        let source_path = if role == SUBAGENT_ROLE_DEFAULT {
            constraints_dir.join(CODEY_SUBAGENT_SOURCE_FILE)
        } else {
            constraints_dir
                .join(CODEY_SUBAGENT_SOURCES_DIR)
                .join(format!("{role}.toml"))
        };
        let runtime_path = runtime_agent_path(constraints_dir, role);
        let (contents, description) = render_runtime_agent(
            source,
            role,
            selection,
            fastctx_instructions,
            remote_compaction_models,
        )?;
        let content_sha256 = crate::fs_util::sha256_hex(&contents);
        prepared.push((
            source_path,
            source,
            RuntimeAgentPlan {
                registration: RuntimeAgentRegistration {
                    role: role.to_string(),
                    description,
                    config_file: runtime_path,
                    content_sha256,
                },
                contents,
            },
        ));
    }

    // 第二步（全部预检通过后才执行磁盘物化）。
    let mut plans = Vec::with_capacity(prepared.len());
    for (source_path, source, plan) in prepared {
        if let Some(parent) = source_path.parent() {
            create_private_dir_all(parent)?;
        }
        rebuild_constraint_file(&source_path, source)?;
        plans.push(plan);
    }
    Ok(plans)
}

fn runtime_agent_path(constraints_dir: &Path, role: &str) -> PathBuf {
    if role == SUBAGENT_ROLE_DEFAULT {
        constraints_dir.join(CODEY_RUNTIME_DEFAULT_AGENT_FILE)
    } else {
        constraints_dir
            .join(CODEY_RUNTIME_AGENTS_DIR)
            .join(format!("{role}.toml"))
    }
}

fn render_runtime_agent(
    source: &str,
    role: &str,
    selection: &SubagentRoleConfig,
    fastctx_instructions: Option<&str>,
    remote_compaction_models: Option<&HashSet<String>>,
) -> Result<(Vec<u8>, String)> {
    let mut document = parse_document(source).context("解析 Codey 子代理约束文件失败")?;
    let model = selection.model.trim();
    anyhow::ensure!(!model.is_empty(), "子代理任务类型 {role} 的模型不能为空");
    let reasoning_effort = selection.reasoning_effort.trim().to_ascii_lowercase();
    anyhow::ensure!(
        SUBAGENT_REASONING_EFFORTS.contains(&reasoning_effort.as_str()),
        "子代理任务类型 {role} 的思考深度无效：{reasoning_effort}"
    );
    let description = document
        .get("description")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .with_context(|| format!("Codey 子代理约束文件缺少非空 description：{role}"))?
        .to_string();
    if let Some(instructions) = fastctx_instructions {
        append_table_constraint_text(
            document.as_table_mut(),
            "developer_instructions",
            instructions,
            "developer_instructions",
        )?;
    }
    append_table_constraint_text(
        document.as_table_mut(),
        "developer_instructions",
        SUBAGENT_TASK_BOUNDARY_GUARD,
        "developer_instructions",
    )?;
    document["name"] = value(role);
    document["model"] = value(model);
    if remote_compaction_models.is_some() {
        document["model_provider"] = value(local_router::ROUTER_PROVIDER_ID);
    }
    document["model_reasoning_effort"] = value(&reasoning_effort);
    let rendered = document_string(&document)?;
    Ok((rendered.into_bytes(), description))
}

fn runtime_agent_hashes(registrations: &[RuntimeAgentRegistration]) -> BTreeMap<String, String> {
    registrations
        .iter()
        .map(|registration| {
            (
                registration.role.clone(),
                registration.content_sha256.clone(),
            )
        })
        .collect()
}

fn apply_isolated_prompt_sources(
    document: &mut DocumentMut,
    fastctx_instructions: Option<&str>,
    collaboration_hint: Option<&str>,
) -> Result<()> {
    remove_guidance_from_table(
        document.as_table_mut(),
        "developer_instructions",
        remove_codey_fastctx_guidance,
    );
    if let Some(instructions) = fastctx_instructions {
        append_table_constraint_text(
            document.as_table_mut(),
            "developer_instructions",
            instructions,
            "developer_instructions",
        )?;
    }
    let Some(multi_agent) = document
        .get_mut("features")
        .and_then(Item::as_table_like_mut)
        .and_then(|features| features.get_mut("multi_agent_v2"))
        .and_then(Item::as_table_like_mut)
    else {
        return Ok(());
    };
    remove_guidance_from_table(
        multi_agent,
        "subagent_developer_instructions",
        remove_codey_fastctx_guidance,
    );
    if let Some(instructions) = fastctx_instructions {
        append_table_constraint_text(
            multi_agent,
            "subagent_developer_instructions",
            instructions,
            "features.multi_agent_v2.subagent_developer_instructions",
        )?;
    }
    if let Some(collaboration_hint) = collaboration_hint {
        let existing = multi_agent
            .get("root_agent_usage_hint_text")
            .and_then(Item::as_str)
            .unwrap_or_default();
        multi_agent.insert(
            "root_agent_usage_hint_text",
            value(append_constraint_text(existing, collaboration_hint)),
        );
    }
    Ok(())
}

fn append_table_constraint_text(
    table: &mut dyn toml_edit::TableLike,
    key: &str,
    addition: &str,
    qualified_key: &str,
) -> Result<()> {
    let existing = table
        .get(key)
        .map(|item| {
            item.as_str()
                .ok_or_else(|| anyhow::anyhow!("{qualified_key} 必须是字符串"))
        })
        .transpose()?
        .unwrap_or_default();
    let combined = append_constraint_text(existing, addition);
    if combined.trim().is_empty() {
        table.remove(key);
    } else {
        table.insert(key, value(combined));
    }
    Ok(())
}

fn optional_file_matches(path: &Path, expected: Option<&[u8]>) -> Result<bool> {
    Ok(read_optional(path)?.as_deref() == expected)
}

fn discard_runtime_lease(home: &Path, marker: &Path, backup_dir: &Path) -> Result<()> {
    // A cancelled startup must not leave either half of the runtime policy
    // journal behind. Clear it before dropping the lease so a cleanup failure
    // preserves the recovery metadata for the next startup.
    crate::subagent_gate::clear_runtime_subagent_policy(home)?;
    remove_optional(marker)?;
    let _ = fs::remove_dir_all(backup_dir);
    Ok(())
}

fn rollback_isolated_runtime_config(
    home: &Path,
    marker: &Path,
    state: &RuntimeConfigLease,
) -> Result<()> {
    if let Some(budget) = &state.context_budget {
        budget.restore(home)?;
    }
    restore_runtime_hooks_file(home, state)?;
    crate::subagent_gate::clear_runtime_subagent_policy(home)?;
    remove_optional(marker)
}

fn restore_optional_bytes(path: &Path, original: Option<&[u8]>) -> Result<()> {
    match original {
        Some(bytes) => atomic_write(path, bytes),
        None => remove_optional(path),
    }
}

fn write_lease(path: &Path, state: &RuntimeConfigLease) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    atomic_write(path, &serde_json::to_vec_pretty(state)?)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuntimeSubagentRepairReason {
    Lease,
    GeneratedRoleFiles,
    RuntimeAttestationPolicy,
}

impl RuntimeSubagentRepairReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Lease => "lease",
            Self::GeneratedRoleFiles => "generated_role_files",
            Self::RuntimeAttestationPolicy => "runtime_attestation_policy",
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct RuntimeSubagentReconcileReport {
    pub repaired: bool,
    pub reasons: Vec<RuntimeSubagentRepairReason>,
}

#[derive(Debug)]
pub(crate) struct SubagentRoleRegistrationChanged;

impl std::fmt::Display for SubagentRoleRegistrationChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("当前 Codex 尚未注册新增的子代理角色，请重启一次以启用动态角色配置")
    }
}

impl std::error::Error for SubagentRoleRegistrationChanged {}

/// Verifies the complete Codey-owned generated role documents, their lease
/// hashes and the child-runtime attestation policy. Any drift is rebuilt from
/// the current saved role matrix. Editable source constraints and user-owned
/// Codex files remain outside this repair boundary.
pub(crate) fn reconcile_runtime_subagent_roles(
    config: &CodeyConfig,
) -> Result<RuntimeSubagentReconcileReport> {
    let marker = lease_marker_path();
    let _runtime_config_lock = RuntimeConfigLock::acquire(&marker)?;
    reconcile_runtime_subagent_roles_at(config, &marker)
}

fn reconcile_runtime_subagent_roles_at(
    config: &CodeyConfig,
    marker: &Path,
) -> Result<RuntimeSubagentReconcileReport> {
    let remote_compaction_models = runtime_agent_remote_compaction_models(config);
    reconcile_runtime_subagent_roles_with_compaction(config, marker, &remote_compaction_models)
}

fn reconcile_runtime_subagent_roles_with_compaction(
    config: &CodeyConfig,
    marker: &Path,
    remote_compaction_models: &HashSet<String>,
) -> Result<RuntimeSubagentReconcileReport> {
    anyhow::ensure!(
        config.subagent_optimization,
        "当前 Codey 配置未启用子代理协作优化"
    );
    let state = fs::read(marker)
        .with_context(|| format!("读取 Codey Codex lease 失败：{}", marker.display()))
        .and_then(|contents| {
            serde_json::from_slice::<RuntimeConfigLease>(&contents)
                .with_context(|| format!("解析 Codey Codex lease 失败：{}", marker.display()))
        })?;
    anyhow::ensure!(
        state.subagent_optimization_applied,
        "当前 Codex 运行时未注册 Codey 子代理任务类型，需要重启 Codex"
    );

    let runtime_roles = runtime_subagent_roles(
        Some(&config.subagent_roles),
        &config.subagent_model,
        &config.subagent_reasoning_effort,
    );
    let registration_roles = runtime_registration_roles(
        &runtime_roles,
        &registered_roles_for_lease(&state),
        &config.subagent_model,
        &config.subagent_reasoning_effort,
    )?;
    let constraints_dir = marker.with_file_name(CODEY_CONSTRAINTS_DIR);
    let fastctx_instructions = runtime_fastctx_instructions(&constraints_dir, &state)?;
    // Router enablement belongs to the running process. Pending settings must
    // not add provider overrides to a process launched without the router.
    let remote_compaction_models = state
        .local_router_applied
        .then_some(remote_compaction_models);
    let plans = plan_runtime_agent_files(
        &constraints_dir,
        &registration_roles,
        fastctx_instructions.as_deref(),
        remote_compaction_models,
    )
    .context("预检 Codey 子代理运行时配置失败；未写入运行时配置")?;
    let expected_hashes = runtime_agent_plan_hashes(&plans);
    let runtime_home = runtime_home_for_lease(&state);
    let lease_matches = state.subagent_model == config.subagent_model
        && state.subagent_reasoning_effort == config.subagent_reasoning_effort
        && state.subagent_roles == runtime_roles
        && !state.runtime_home.as_os_str().is_empty()
        && state.runtime_agent_schema_version == RUNTIME_AGENT_SCHEMA_VERSION
        && state.runtime_agent_hashes == expected_hashes
        && remote_compaction_models.is_none_or(|models| state.remote_compaction_models == *models);
    let generated_files_match = runtime_agent_files_match(&plans)?;
    let runtime_policy_matches = crate::subagent_gate::runtime_subagent_policy_matches(
        &runtime_home,
        &runtime_roles,
        &expected_hashes,
    )?;
    let mut reasons = Vec::new();
    if !lease_matches {
        reasons.push(RuntimeSubagentRepairReason::Lease);
    }
    if !generated_files_match {
        reasons.push(RuntimeSubagentRepairReason::GeneratedRoleFiles);
    }
    if !runtime_policy_matches {
        reasons.push(RuntimeSubagentRepairReason::RuntimeAttestationPolicy);
    }
    if reasons.is_empty() {
        return Ok(RuntimeSubagentReconcileReport::default());
    }

    refresh_runtime_subagent_roles_at(config, marker, remote_compaction_models)?;
    Ok(RuntimeSubagentReconcileReport {
        repaired: true,
        reasons,
    })
}

fn runtime_agent_files_match(plans: &[RuntimeAgentPlan]) -> Result<bool> {
    for plan in plans {
        let contents = match fs::read(&plan.registration.config_file) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "读取 Codey 子代理运行时文件失败：{}",
                        plan.registration.config_file.display()
                    )
                });
            }
        };
        if contents != plan.contents
            || crate::fs_util::sha256_hex(&contents) != plan.registration.content_sha256
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn runtime_agent_plan_hashes(plans: &[RuntimeAgentPlan]) -> BTreeMap<String, String> {
    plans
        .iter()
        .map(|plan| {
            (
                plan.registration.role.clone(),
                plan.registration.content_sha256.clone(),
            )
        })
        .collect()
}

fn runtime_fastctx_instructions(
    constraints_dir: &Path,
    state: &RuntimeConfigLease,
) -> Result<Option<String>> {
    if state.fastctx_command.is_some() {
        rebuild_constraint_file(
            &constraints_dir.join(CODEY_FASTCTX_INSTRUCTIONS_FILE),
            CODEY_FASTCTX_GUIDANCE,
        )?;
        Ok(Some(CODEY_FASTCTX_GUIDANCE.to_string()))
    } else {
        Ok(None)
    }
}

fn runtime_home_for_lease(state: &RuntimeConfigLease) -> PathBuf {
    if state.runtime_home.as_os_str().is_empty() {
        codex_home().to_path_buf()
    } else {
        state.runtime_home.clone()
    }
}

pub(crate) fn restore_runtime_config_for_router_mode(
    home: &Path,
    repair_router_config: bool,
) -> Result<bool> {
    let marker = lease_marker_path();
    let _runtime_config_lock = RuntimeConfigLock::acquire(&marker)?;
    restore_runtime_config_at(home, &marker, repair_router_config)
}

fn restore_runtime_config_at(
    home: &Path,
    marker: &Path,
    repair_router_config: bool,
) -> Result<bool> {
    let state = match fs::read_to_string(marker) {
        Ok(contents) => serde_json::from_str::<RuntimeConfigLease>(&contents)
            .with_context(|| format!("解析 Codey Codex lease 失败：{}", marker.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return if repair_router_config {
                restore_persistent_router_resume_shim_if_owned(home)
            } else {
                Ok(false)
            };
        }
        Err(error) => return Err(error.into()),
    };
    let repair_router_config = repair_router_config || state.local_router_applied;
    // 预算和 Hook 的恢复均保留用户在运行期间做出的修改。
    rollback_isolated_runtime_config(home, marker, &state)?;
    if repair_router_config {
        let _ = restore_persistent_router_resume_shim_if_owned(home)?;
    }
    Ok(true)
}

fn runtime_agent_remote_compaction_models(config: &CodeyConfig) -> HashSet<String> {
    config
        .runtime_remote_compaction_model_aliases()
        .iter()
        .map(|model| crate::model_id::key(model))
        .collect()
}

fn restore_persistent_router_resume_shim_if_owned(home: &Path) -> Result<bool> {
    let config_path = home.join("config.toml");
    let manager = ConfigManager::new(&config_path);
    let snapshot = manager.load()?;
    if !snapshot.exists() {
        return Ok(false);
    }
    let mut document = snapshot.document().clone();
    let codey_router_owned = document_provider_table(&document, local_router::ROUTER_PROVIDER_ID)
        .is_some_and(codey_router_provider_table_is_codey_owned);
    if !codey_router_owned || !ensure_persistent_router_resume_shim(&mut document)? {
        return Ok(false);
    }
    manager.replace_document(
        Some(snapshot.revision()),
        document,
        "restore persistent codey_router resume shim",
        "codex_config.restore_persistent_router_resume_shim",
    )?;
    Ok(true)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReservedProviderRename {
    pub(crate) from: String,
    pub(crate) to: String,
}

/// Renames custom providers that reuse a Codex built-in Provider ID. Codex
/// refuses to load such a config, so the process exits before Codey can patch
/// anything; renaming keeps the user's endpoint reachable and is the same
/// remedy Codex suggests in its own error message.
pub(crate) fn repair_reserved_provider_ids(home: &Path) -> Result<Vec<ReservedProviderRename>> {
    let config_path = home.join("config.toml");
    let manager = ConfigManager::new(&config_path);
    let snapshot = manager.load()?;
    if !snapshot.exists() {
        return Ok(Vec::new());
    }
    let mut document = snapshot.document().clone();
    let renames = rename_reserved_provider_tables(&mut document);
    if renames.is_empty() {
        return Ok(renames);
    }
    manager.replace_document(
        Some(snapshot.revision()),
        document,
        "rename reserved built-in provider ids",
        "codex_config.repair_reserved_provider_ids",
    )?;
    Ok(renames)
}

fn rename_reserved_provider_tables(document: &mut DocumentMut) -> Vec<ReservedProviderRename> {
    let mut renames = Vec::new();
    for reserved in RESERVED_BUILTIN_PROVIDER_IDS {
        let Some(container) = document.get_mut("model_providers") else {
            return renames;
        };
        if !provider_entry_is_custom(container, reserved) {
            continue;
        }
        let taken = provider_keys(container);
        let Some(target) = available_provider_id(reserved, &taken) else {
            continue;
        };
        if !rename_provider_entry(container, reserved, &target) {
            continue;
        }
        renames.push(ReservedProviderRename {
            from: (*reserved).to_string(),
            to: target,
        });
    }
    if !renames.is_empty() {
        reassign_provider_references(document, &renames);
    }
    renames
}

fn provider_entry_is_custom(container: &Item, id: &str) -> bool {
    container
        .get(id)
        .is_some_and(|provider| provider.as_table_like().is_some())
}

fn provider_keys(container: &Item) -> Vec<String> {
    match container {
        Item::Table(providers) => providers.iter().map(|(key, _)| key.to_string()).collect(),
        Item::Value(Value::InlineTable(providers)) => {
            providers.iter().map(|(key, _)| key.to_string()).collect()
        }
        _ => Vec::new(),
    }
}

fn available_provider_id(reserved: &str, taken: &[String]) -> Option<String> {
    let base = format!("{reserved}{RESERVED_PROVIDER_RENAME_SUFFIX}");
    if !taken.iter().any(|key| key == &base) {
        return Some(base);
    }
    (2..)
        .map(|index| format!("{base}-{index}"))
        .find(|candidate| !taken.iter().any(|key| key == candidate))
}

fn rename_provider_entry(container: &mut Item, from: &str, to: &str) -> bool {
    match container {
        Item::Table(providers) => match providers.remove(from) {
            Some(provider) => {
                providers.insert(to, provider);
                true
            }
            None => false,
        },
        Item::Value(Value::InlineTable(providers)) => match providers.remove(from) {
            Some(provider) => {
                providers.insert(to, provider);
                true
            }
            None => false,
        },
        _ => false,
    }
}

fn reassign_provider_references(document: &mut DocumentMut, renames: &[ReservedProviderRename]) {
    for rename in renames {
        if document_model_provider(document).as_deref() == Some(rename.from.as_str()) {
            document["model_provider"] = value(rename.to.as_str());
        }
        let Some(profiles) = document.get_mut("profiles") else {
            continue;
        };
        match profiles {
            Item::Table(profiles) => {
                for (_, profile) in profiles.iter_mut() {
                    replace_model_provider_reference(profile, &rename.from, &rename.to);
                }
            }
            Item::Value(Value::InlineTable(profiles)) => {
                for (_, profile) in profiles.iter_mut() {
                    replace_inline_model_provider_reference(profile, &rename.from, &rename.to);
                }
            }
            _ => {}
        }
    }
}

fn document_model_provider(document: &DocumentMut) -> Option<String> {
    document
        .get("model_provider")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
        .map(ToString::to_string)
}

fn replace_model_provider_reference(profile: &mut Item, from: &str, to: &str) -> bool {
    let Some(table) = profile.as_table_mut() else {
        return false;
    };
    if table
        .get("model_provider")
        .and_then(Item::as_str)
        .map(str::trim)
        != Some(from)
    {
        return false;
    }
    table["model_provider"] = value(to);
    true
}

fn replace_inline_model_provider_reference(profile: &mut Value, from: &str, to: &str) -> bool {
    let Some(table) = profile.as_inline_table_mut() else {
        return false;
    };
    if table
        .get("model_provider")
        .and_then(Value::as_str)
        .map(str::trim)
        != Some(from)
    {
        return false;
    }
    table.insert("model_provider", Value::from(to));
    true
}

/// Idle/restore disk table for `codey_router`. Codex Desktop looks up a
/// thread's saved `model_provider` in `config.toml`; older releases stamped
/// launch-only `codey_router` into rollout/SQLite, then deleted that table on
/// repair. A non-loopback, non-secret shim keeps those threads loadable when
/// Codey is not running, without selecting `codey_router` as the user's
/// provider. While the local router is up, [`prepare_runtime_router_disk_provider_at`]
/// replaces this with the live loopback API-key table so third-party catalog
/// aliases are not sent to ChatGPT-account transport.
pub fn prepare_persistent_router_resume_shim(home: &Path) -> Result<bool> {
    let marker = lease_marker_path();
    let _runtime_config_lock = RuntimeConfigLock::acquire(&marker)?;
    prepare_persistent_router_resume_shim_at(home)
}

pub(crate) fn prepare_persistent_router_resume_shim_at(home: &Path) -> Result<bool> {
    let config_path = home.join("config.toml");
    let manager = ConfigManager::new(&config_path);
    let snapshot = manager.load()?;
    if !snapshot.exists() {
        return Ok(false);
    }
    let mut document = snapshot.document().clone();
    if !ensure_persistent_router_resume_shim(&mut document)? {
        return Ok(false);
    }
    manager.replace_document(
        Some(snapshot.revision()),
        document,
        "install persistent codey_router resume shim",
        "codex_config.prepare_persistent_router_resume_shim",
    )?;
    Ok(true)
}

/// 回环 Provider 的磁盘表与进程覆盖保持一致，供 Desktop 恢复已保存的会话；
/// 压缩协议统一声明为 V2，实际由网关按目标线路分流。
pub(crate) fn prepare_runtime_router_disk_provider_at(
    home: &Path,
    endpoint: &RuntimeRouterEndpoint,
) -> Result<bool> {
    let config_path = home.join("config.toml");
    let manager = ConfigManager::new(&config_path);
    let snapshot = manager.load()?;
    if !snapshot.exists() {
        return Ok(false);
    }
    let mut document = snapshot.document().clone();
    if user_owned_router_provider_occupies_id(&document) {
        return Ok(false);
    }
    let providers = runtime_router_provider_tables(endpoint);
    if providers
        .iter()
        .all(|(id, table)| runtime_router_disk_provider_matches(&document, id, table))
    {
        return Ok(false);
    }
    for (id, table) in providers {
        write_persistent_router_shim(&mut document, id, table)?;
    }
    manager.replace_document(
        Some(snapshot.revision()),
        document,
        "install runtime codey_router loopback provider",
        "codex_config.prepare_runtime_router_disk_provider",
    )?;
    Ok(true)
}

pub(crate) fn user_owned_router_provider_occupies_id(document: &DocumentMut) -> bool {
    local_router::OWNED_ROUTER_PROVIDER_IDS.iter().any(|id| {
        document_provider_item(document, id).is_some_and(|item| {
            item.as_table_like()
                .is_none_or(|provider| !codey_router_provider_table_is_codey_owned(provider))
        })
    })
}

fn codey_router_provider_table_is_codey_owned(provider: &dyn TableLike) -> bool {
    let has_codey_token_header = provider
        .get("http_headers")
        .and_then(Item::as_table_like)
        .is_some_and(|headers| headers.contains_key(local_router::ROUTER_AUTH_HEADER));
    let has_codey_name = table_like_str(provider, "name") == Some(LOCAL_ROUTER_PROVIDER_NAME);
    has_codey_token_header || has_codey_name
}

fn ensure_persistent_router_resume_shim(doc: &mut DocumentMut) -> Result<bool> {
    let desired = persistent_router_shim_table(doc);
    let occupied = user_owned_router_provider_occupies_id(doc);
    let mut changed = false;
    for id in local_router::ROUTER_PROVIDER_IDS {
        if occupied && document_provider_item(doc, id).is_none() {
            continue;
        }
        if document_provider_item(doc, id).is_some_and(|item| {
            item.as_table_like()
                .is_none_or(|table| !codey_router_provider_table_is_codey_owned(table))
        }) {
            continue;
        }
        if !persistent_router_shim_matches(doc, id, &desired) {
            write_persistent_router_shim(doc, id, desired.clone())?;
            changed = true;
        }
    }
    Ok(changed)
}

fn persistent_router_shim_table(doc: &DocumentMut) -> Table {
    let source = persistent_router_shim_source(doc);
    let source_base_url = source
        .and_then(|provider| table_like_str(provider, "base_url"))
        .filter(|url| !is_loopback_http_url(url));
    let base_url = source_base_url.unwrap_or(CHATGPT_CODEX_BASE_URL);
    let requires_openai_auth = source
        .and_then(|provider| table_like_bool(provider, "requires_openai_auth"))
        .unwrap_or(base_url == CHATGPT_CODEX_BASE_URL);
    let mut provider = Table::new();
    provider["name"] = value(LOCAL_ROUTER_PROVIDER_NAME);
    provider["base_url"] = value(base_url);
    provider["wire_api"] = value("responses");
    provider["requires_openai_auth"] = value(requires_openai_auth);
    provider["supports_websockets"] = value(false);
    provider["capabilities"]["remote_compaction"] = value("v2");
    provider
}

fn persistent_router_shim_source(doc: &DocumentMut) -> Option<&dyn TableLike> {
    if let Some(selected) = persistent_non_router_provider_id(doc)
        && let Some(provider) = document_provider_table(doc, selected)
    {
        return Some(provider);
    }
    unique_non_router_provider_table(doc)
}

fn persistent_non_router_provider_id(doc: &DocumentMut) -> Option<&str> {
    doc.get("model_provider")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|provider| !provider.is_empty() && !local_router::is_router_provider(provider))
}

fn unique_non_router_provider_table(doc: &DocumentMut) -> Option<&dyn TableLike> {
    let providers = doc.get("model_providers").and_then(Item::as_table_like)?;
    let mut other = None;
    for (key, item) in providers.iter() {
        if local_router::is_router_provider(key) {
            continue;
        }
        let Some(provider) = item.as_table_like() else {
            continue;
        };
        if other.is_some() {
            return None;
        }
        other = Some(provider);
    }
    other
}

fn runtime_router_disk_provider_matches(doc: &DocumentMut, id: &str, desired: &Table) -> bool {
    let Some(existing) = document_provider_table(doc, id) else {
        return false;
    };
    if !codey_router_provider_table_is_codey_owned(existing) {
        return false;
    }
    table_like_str(existing, "name") == table_str(desired, "name")
        && table_like_str(existing, "base_url") == table_str(desired, "base_url")
        && table_like_str(existing, "wire_api") == table_str(desired, "wire_api")
        && table_like_bool(existing, "requires_openai_auth")
            == table_bool(desired, "requires_openai_auth")
        && table_like_bool(existing, "supports_websockets")
            == table_bool(desired, "supports_websockets")
        && table_like_str(existing, "experimental_bearer_token")
            == table_str(desired, "experimental_bearer_token")
        && provider_header_str(existing, local_router::ROUTER_AUTH_HEADER)
            == provider_header_str(desired, local_router::ROUTER_AUTH_HEADER)
        && provider_capabilities_match(existing, desired)
}

fn provider_capabilities_match(existing: &dyn TableLike, desired: &dyn TableLike) -> bool {
    let capability = |provider: &dyn TableLike| {
        provider
            .get("capabilities")
            .and_then(Item::as_table_like)
            .and_then(|capabilities| table_like_str(capabilities, "remote_compaction"))
            .map(str::to_owned)
    };
    capability(existing).is_some() && capability(existing) == capability(desired)
}

fn provider_header_str<'a>(provider: &'a dyn TableLike, key: &str) -> Option<&'a str> {
    provider
        .get("http_headers")
        .and_then(Item::as_table_like)
        .and_then(|headers| table_like_str(headers, key))
}

fn persistent_router_shim_matches(doc: &DocumentMut, id: &str, desired: &Table) -> bool {
    let Some(existing) = document_provider_table(doc, id) else {
        return false;
    };
    if !codey_router_provider_table_is_codey_owned(existing) {
        return false;
    }
    if provider_has_router_secret(existing) {
        return false;
    }
    let existing_url = table_like_str(existing, "base_url").unwrap_or_default();
    if is_loopback_http_url(existing_url) {
        return false;
    }
    table_like_str(existing, "name") == table_str(desired, "name")
        && table_like_str(existing, "base_url") == table_str(desired, "base_url")
        && table_like_str(existing, "wire_api") == table_str(desired, "wire_api")
        && table_like_bool(existing, "requires_openai_auth")
            == table_bool(desired, "requires_openai_auth")
        && table_like_bool(existing, "supports_websockets") == Some(false)
        && provider_capabilities_match(existing, desired)
}

fn provider_has_router_secret(provider: &dyn TableLike) -> bool {
    let has_token_header = provider
        .get("http_headers")
        .and_then(Item::as_table_like)
        .is_some_and(|headers| headers.contains_key(local_router::ROUTER_AUTH_HEADER));
    let has_bearer = table_like_str(provider, "experimental_bearer_token").is_some();
    has_token_header || has_bearer
}

fn write_persistent_router_shim(doc: &mut DocumentMut, id: &str, table: Table) -> Result<()> {
    match doc.get_mut("model_providers") {
        None => {
            let mut providers = Table::new();
            providers.insert(id, Item::Table(table));
            doc["model_providers"] = Item::Table(providers);
        }
        Some(item) => {
            if let Some(providers) = item.as_table_mut() {
                providers.insert(id, Item::Table(table));
            } else if let Some(providers) = item.as_inline_table_mut() {
                providers.insert(id, Value::InlineTable(table_values_to_inline(&table)));
            } else {
                bail!("model_providers 必须是 TOML table");
            }
        }
    }
    Ok(())
}

fn table_values_to_inline(table: &Table) -> InlineTable {
    let mut inline = InlineTable::new();
    for (key, item) in table.iter() {
        if let Some(value) = item.as_value() {
            inline.insert(key, value.clone());
        } else if let Some(nested) = item.as_table() {
            inline.insert(key, Value::InlineTable(table_values_to_inline(nested)));
        }
    }
    inline
}

fn document_provider_item<'a>(doc: &'a DocumentMut, id: &str) -> Option<&'a Item> {
    doc.get("model_providers")
        .and_then(Item::as_table_like)
        .and_then(|providers| providers.get(id))
}

fn document_provider_table<'a>(doc: &'a DocumentMut, id: &str) -> Option<&'a dyn TableLike> {
    document_provider_item(doc, id).and_then(Item::as_table_like)
}

fn table_like_str<'a>(table: &'a dyn TableLike, key: &str) -> Option<&'a str> {
    table
        .get(key)
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn table_like_bool(table: &dyn TableLike, key: &str) -> Option<bool> {
    table.get(key).and_then(Item::as_bool)
}

fn table_str<'a>(table: &'a Table, key: &str) -> Option<&'a str> {
    table
        .get(key)
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn table_bool(table: &Table, key: &str) -> Option<bool> {
    table.get(key).and_then(Item::as_bool)
}

fn is_loopback_http_url(url: &str) -> bool {
    let url = url.trim();
    url.starts_with("http://127.0.0.1:")
        || url.starts_with("http://localhost:")
        || url.starts_with("http://[::1]:")
        || url.starts_with("https://127.0.0.1:")
        || url.starts_with("https://localhost:")
        || url.starts_with("https://[::1]:")
}

fn restore_runtime_hooks_file(home: &Path, state: &RuntimeConfigLease) -> Result<()> {
    if !state.runtime_hooks_applied {
        return Ok(());
    }
    let hooks_path = home.join("hooks.json");
    let Some(current) = read_optional(&hooks_path)? else {
        return Ok(());
    };
    let applied = fs::read(state.backup_dir.join(APPLIED_HOOKS_JSON_FILE))
        .context("找不到 Codey 已应用 hooks.json 租约快照")?;
    let original = if state.original_hooks_file_exists {
        Some(
            fs::read(state.backup_dir.join("hooks.json"))
                .context("找不到 Codex 原 hooks.json 租约快照")?,
        )
    } else {
        None
    };
    if current == applied {
        return restore_optional_bytes(&hooks_path, original.as_deref());
    }

    // A user may edit hooks.json while Codey is running. In that case remove
    // only Codey's identifiable command groups and retain all concurrent edits.
    let Ok(mut document) = serde_json::from_slice::<serde_json::Value>(&current) else {
        return Ok(());
    };
    let Some(root) = document.as_object_mut() else {
        return Ok(());
    };
    if let Some(hooks) = root
        .get_mut("hooks")
        .and_then(serde_json::Value::as_object_mut)
    {
        for groups in hooks.values_mut() {
            if let Some(groups) = groups.as_array_mut() {
                groups.retain(|group| !json_hook_group_is_codey_owned(group));
            }
        }
        hooks.retain(|_, groups| !groups.as_array().is_some_and(Vec::is_empty));
        if hooks.is_empty() && !state.original_hooks_file_exists {
            root.remove("hooks");
        }
    }
    if !state.original_hooks_file_exists
        && root.get("description").and_then(serde_json::Value::as_str)
            == Some(CODEY_HOOKS_DESCRIPTION)
    {
        root.remove("description");
    }
    if root.is_empty() && !state.original_hooks_file_exists {
        remove_optional(&hooks_path)
    } else {
        let mut rendered = serde_json::to_vec_pretty(&document)?;
        rendered.push(b'\n');
        atomic_write(&hooks_path, &rendered)
    }
}

fn fastctx_table_server_is_codey_owned(server: &Table) -> bool {
    server
        .get("args")
        .and_then(Item::as_array)
        .is_some_and(arguments_have_codey_fastctx_marker)
}

fn ensure_child_table<'a>(parent: &'a mut Table, key: &str) -> Result<&'a mut Table> {
    if parent.get(key).is_none() {
        parent.insert(key, Item::Table(Table::new()));
    }
    parent
        .get_mut(key)
        .and_then(Item::as_table_mut)
        .ok_or_else(|| anyhow::anyhow!("{key} 必须是 TOML table"))
}

/// Reads the provider bucket selected by the current Codex configuration.
/// Codex defaults to its built-in `openai` provider when the root key is absent.
pub fn current_model_provider(home: &Path) -> Result<String> {
    let config_path = home.join("config.toml");
    let doc = read_codex_config_document(&config_path)?;
    Ok(doc
        .get("model_provider")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
        .unwrap_or(BUILTIN_OPENAI_PROVIDER_ID)
        .to_string())
}

pub(crate) fn fast_context_tools_status(home: &Path) -> Result<FastContextToolsStatus> {
    let config_path = home.join("config.toml");
    let document = read_codex_config_document(&config_path)?;
    Ok(fast_context_tools_status_from_document(&document))
}

#[cfg(test)]
pub fn patch_config(existing: &str, use_official_catalog: bool) -> Result<String> {
    let model_catalog_path =
        use_official_catalog.then(|| Path::new(crate::model_catalog::relative_path()));
    patch_config_with_fastctx(existing, model_catalog_path, None, None, false)
}

#[cfg(test)]
fn patch_config_with_fastctx(
    existing: &str,
    model_catalog_path: Option<&Path>,
    default_model: Option<&str>,
    fastctx_command: Option<&Path>,
    subagent_optimization: bool,
) -> Result<String> {
    patch_config_with_fastctx_mode(
        existing,
        RouterPatchOptions {
            config_path: Path::new("config.toml"),
            model_catalog_path,
            default_model,
            fastctx_command,
            subagent_optimization,
            subagent_model: DEFAULT_SUBAGENT_MODEL,
            subagent_reasoning_effort: DEFAULT_SUBAGENT_REASONING_EFFORT,
            scope_guard: false,
            local_router: Some(test_runtime_router_endpoint()),
        },
    )
}

#[cfg(test)]
fn test_runtime_router_endpoint() -> &'static RuntimeRouterEndpoint {
    static ENDPOINT: OnceLock<RuntimeRouterEndpoint> = OnceLock::new();
    ENDPOINT.get_or_init(|| RuntimeRouterEndpoint {
        base_url: "http://127.0.0.1:43127/v1".to_string(),
        token: "test-router-token".to_string(),
        supports_websockets: false,
        supports_remote_compaction: false,
        requires_openai_auth: false,
    })
}

struct RouterPatchOptions<'a> {
    config_path: &'a Path,
    model_catalog_path: Option<&'a Path>,
    default_model: Option<&'a str>,
    fastctx_command: Option<&'a Path>,
    subagent_optimization: bool,
    subagent_model: &'a str,
    subagent_reasoning_effort: &'a str,
    scope_guard: bool,
    local_router: Option<&'a RuntimeRouterEndpoint>,
}

#[cfg(test)]
fn patch_config_with_fastctx_mode(
    existing: &str,
    options: RouterPatchOptions<'_>,
) -> Result<String> {
    let mut doc = parse_document(existing)?;
    patch_document_with_fastctx_mode(&mut doc, options)?;
    document_string(&doc)
}

fn patch_document_with_fastctx_mode(
    doc: &mut DocumentMut,
    options: RouterPatchOptions<'_>,
) -> Result<()> {
    let RouterPatchOptions {
        config_path,
        model_catalog_path,
        default_model,
        fastctx_command,
        subagent_optimization,
        subagent_model,
        subagent_reasoning_effort,
        scope_guard,
        local_router,
    } = options;
    if let Some(local_router) = local_router {
        ensure_provider_table(doc)?;
        for (id, table) in runtime_router_provider_tables(local_router) {
            doc["model_providers"]
                .as_table_mut()
                .expect("model_providers was initialized")[id] = Item::Table(table);
        }
        doc["model_provider"] = value(local_router::ROUTER_PROVIDER_ID);
        update_model_catalog_reference(doc, config_path, model_catalog_path);
        set_model_selection(doc, default_model);
    }
    enable_desktop_reasoning_efforts(doc)?;
    set_runtime_model_defaults(doc);
    let fastctx_namespace = if let Some(command) = fastctx_command {
        enable_fast_context_tools(doc, command)?
    } else {
        disable_fast_context_tools(doc);
        None
    };
    if subagent_optimization {
        enable_subagent_optimization(
            doc,
            subagent_model,
            subagent_reasoning_effort,
            fastctx_namespace.as_deref(),
        )?;
    }
    if fastctx_namespace.is_some() || scope_guard {
        // Hook definitions live in the runtime hooks.json built by
        // `build_runtime_hooks_file`; the TOML document only carries the
        // feature flag that `build_isolated_runtime_overrides` forwards.
        enable_hooks_feature(doc)?;
    }
    Ok(())
}

fn enable_subagent_optimization(
    doc: &mut DocumentMut,
    subagent_model: &str,
    subagent_reasoning_effort: &str,
    fastctx_namespace: Option<&str>,
) -> Result<()> {
    let subagent_model = subagent_model.trim();
    if subagent_model.is_empty() {
        bail!("子代理模型不能为空");
    }
    let subagent_reasoning_effort = subagent_reasoning_effort.trim().to_ascii_lowercase();
    if !SUBAGENT_REASONING_EFFORTS.contains(&subagent_reasoning_effort.as_str()) {
        bail!("子代理思考深度无效：{subagent_reasoning_effort}");
    }
    let inherited_developer_instructions = doc
        .get("developer_instructions")
        .and_then(Item::as_str)
        .unwrap_or_default()
        .to_string();
    let agents = ensure_root_table(doc, "agents")?;
    agents["enabled"] = value(true);
    let has_valid_concurrency = agents
        .get("max_concurrent_threads_per_session")
        .and_then(Item::as_integer)
        .is_some_and(|concurrency| concurrency > 0);
    if !has_valid_concurrency {
        agents["max_concurrent_threads_per_session"] = value(DEFAULT_SUBAGENT_MAX_CONCURRENCY);
    }
    agents["default_subagent_model"] = value(subagent_model);
    agents["default_subagent_reasoning_effort"] = value(subagent_reasoning_effort);
    let features = ensure_root_table(doc, "features")?;
    if features.get("multi_agent_v2").is_none() {
        features["multi_agent_v2"] = Item::Table(Table::new());
    }
    let multi_agent = features["multi_agent_v2"]
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("features.multi_agent_v2 必须是 TOML table"))?;
    // Keep the v2 flag for current runtime compatibility; the public subagent
    // settings now live under [agents].
    multi_agent["enabled"] = value(true);
    multi_agent["wait_agent_enabled"] = value(true);
    multi_agent["hide_spawn_agent_metadata"] = value(true);
    multi_agent["expose_spawn_agent_model_overrides"] = value(false);
    multi_agent["tool_namespace"] = value("agents");
    multi_agent["min_wait_timeout_ms"] = value(10_000);
    // wait_agent returns as soon as a child finishes or the user sends input,
    // so a longer ceiling only removes idle timeout round trips.
    multi_agent["default_wait_timeout_ms"] = value(120_000);
    multi_agent["max_wait_timeout_ms"] = value(120_000);
    let existing_root_usage_hint = multi_agent
        .get("root_agent_usage_hint_text")
        .map(|item| {
            item.as_str().ok_or_else(|| {
                anyhow::anyhow!("features.multi_agent_v2.root_agent_usage_hint_text 必须是字符串")
            })
        })
        .transpose()?
        .unwrap_or_default();
    multi_agent["root_agent_usage_hint_text"] = value(append_root_agent_collaboration_usage_hint(
        existing_root_usage_hint,
    ));
    multi_agent["multi_agent_mode_hint_text"] = value(ROOT_AGENT_MULTI_AGENT_MODE_HINT);
    if let Some(namespace) = fastctx_namespace {
        if multi_agent.get("subagent_developer_instructions").is_none() {
            multi_agent["subagent_developer_instructions"] =
                value(inherited_developer_instructions);
        }
        apply_fastctx_guidance_to_table(
            multi_agent,
            "subagent_developer_instructions",
            namespace,
            "features.multi_agent_v2.subagent_developer_instructions",
        )?;
    }
    features["hooks"] = value(true);
    Ok(())
}

#[derive(Clone, Copy)]
struct CodeyHookSpec {
    toml_event: &'static str,
    event_key: &'static str,
    matcher: Option<&'static str>,
    timeout_seconds: u64,
}

struct RuntimeHookTrustEntry {
    state_key: String,
    trusted_hash: String,
}

struct RuntimeHooksFile {
    contents: Vec<u8>,
    trust_entries: Vec<RuntimeHookTrustEntry>,
}

const SUBAGENT_GATE_HOOKS: [CodeyHookSpec; 7] = [
    CodeyHookSpec {
        toml_event: "PreToolUse",
        event_key: "pre_tool_use",
        matcher: Some("*"),
        timeout_seconds: crate::subagent_gate::HOOK_TIMEOUT_SECONDS,
    },
    CodeyHookSpec {
        toml_event: "PostToolUse",
        event_key: "post_tool_use",
        matcher: Some(crate::subagent_orchestrator::POST_TOOL_HOOK_MATCHER),
        timeout_seconds: crate::subagent_gate::HOOK_TIMEOUT_SECONDS,
    },
    CodeyHookSpec {
        toml_event: "UserPromptSubmit",
        event_key: "user_prompt_submit",
        matcher: None,
        timeout_seconds: crate::subagent_gate::HOOK_TIMEOUT_SECONDS,
    },
    CodeyHookSpec {
        toml_event: "SubagentStart",
        event_key: "subagent_start",
        matcher: None,
        timeout_seconds: crate::subagent_gate::HOOK_TIMEOUT_SECONDS,
    },
    CodeyHookSpec {
        toml_event: "SubagentStop",
        event_key: "subagent_stop",
        matcher: None,
        timeout_seconds: crate::subagent_gate::HOOK_TIMEOUT_SECONDS,
    },
    CodeyHookSpec {
        toml_event: "Stop",
        event_key: "stop",
        matcher: None,
        timeout_seconds: crate::subagent_gate::HOOK_TIMEOUT_SECONDS,
    },
    CodeyHookSpec {
        toml_event: "SessionEnd",
        event_key: "session_end",
        matcher: None,
        timeout_seconds: crate::subagent_gate::SESSION_END_HOOK_TIMEOUT_SECONDS,
    },
];

const FASTCTX_ROUTE_HOOKS: [CodeyHookSpec; 1] = [CodeyHookSpec {
    toml_event: "PreToolUse",
    event_key: "pre_tool_use",
    matcher: Some(crate::fastctx_route_gate::HOOK_MATCHER),
    timeout_seconds: crate::fastctx_route_gate::HOOK_TIMEOUT_SECONDS,
}];

const SCOPE_GUARD_HOOKS: [CodeyHookSpec; 2] = [
    CodeyHookSpec {
        toml_event: "SessionStart",
        event_key: "session_start",
        matcher: Some(crate::scope_guard::SESSION_START_MATCHER),
        timeout_seconds: crate::scope_guard::HOOK_TIMEOUT_SECONDS,
    },
    CodeyHookSpec {
        toml_event: "SubagentStart",
        event_key: "subagent_start",
        matcher: None,
        timeout_seconds: crate::scope_guard::HOOK_TIMEOUT_SECONDS,
    },
];

fn build_runtime_hooks_file(
    existing: Option<&[u8]>,
    hooks_path: &Path,
    subagent_commands: Option<&crate::subagent_gate::HookCommands>,
    fastctx_commands: Option<&crate::subagent_gate::HookCommands>,
    combined_commands: Option<&crate::subagent_gate::HookCommands>,
    scope_guard_commands: Option<&crate::subagent_gate::HookCommands>,
) -> Result<RuntimeHooksFile> {
    let mut root = match existing {
        Some(existing) => serde_json::from_slice::<serde_json::Value>(existing)
            .context("解析 Codex hooks.json 失败")?,
        None => serde_json::json!({
            "description": CODEY_HOOKS_DESCRIPTION,
            "hooks": {},
        }),
    };
    let root = root
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Codex hooks.json 顶层必须是 JSON object"))?;
    if !root.contains_key("hooks") {
        root.insert("hooks".to_string(), serde_json::json!({}));
    }
    let hooks = root
        .get_mut("hooks")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| anyhow::anyhow!("Codex hooks.json 的 hooks 必须是 JSON object"))?;
    for groups in hooks.values_mut() {
        if let Some(groups) = groups.as_array_mut() {
            groups.retain(|group| !json_hook_group_is_codey_owned(group));
        }
    }

    let mut hook_plans = Vec::with_capacity(4);
    if let Some(subagent_commands) = subagent_commands {
        if let Some(combined_commands) = combined_commands {
            hook_plans.push((&SUBAGENT_GATE_HOOKS[..1], combined_commands));
            hook_plans.push((&SUBAGENT_GATE_HOOKS[1..], subagent_commands));
        } else {
            hook_plans.push((&SUBAGENT_GATE_HOOKS[..], subagent_commands));
        }
    }
    if let Some(fastctx_commands) = fastctx_commands {
        hook_plans.push((&FASTCTX_ROUTE_HOOKS[..], fastctx_commands));
    }
    if let Some(scope_guard_commands) = scope_guard_commands {
        hook_plans.push((&SCOPE_GUARD_HOOKS[..], scope_guard_commands));
    }
    let mut trust_entries =
        Vec::with_capacity(hook_plans.iter().map(|(specs, _)| specs.len()).sum());
    for (specs, commands) in hook_plans {
        let selected_command = if cfg!(windows) {
            commands.command_windows.as_str()
        } else {
            commands.command.as_str()
        };
        for &spec in specs {
            let groups = hooks
                .entry(spec.toml_event.to_string())
                .or_insert_with(|| serde_json::Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or_else(|| {
                    anyhow::anyhow!("hooks.json hooks.{} 必须是数组", spec.toml_event)
                })?;
            let group_index = groups.len();
            let mut group = serde_json::Map::new();
            if let Some(matcher) = spec.matcher {
                group.insert(
                    "matcher".to_string(),
                    serde_json::Value::String(matcher.to_string()),
                );
            }
            group.insert(
                "hooks".to_string(),
                serde_json::json!([{
                    "type": "command",
                    "command": commands.command,
                    "commandWindows": commands.command_windows,
                    "timeout": spec.timeout_seconds,
                }]),
            );
            groups.push(serde_json::Value::Object(group));

            let state_key = format!(
                "{}:{}:{group_index}:0",
                hooks_path.display(),
                spec.event_key
            );
            let trusted_hash = crate::subagent_gate::hook_trust_hash(
                spec.event_key,
                spec.matcher,
                selected_command,
                spec.timeout_seconds,
            );
            trust_entries.push(RuntimeHookTrustEntry {
                state_key,
                trusted_hash,
            });
        }
    }
    let mut rendered = serde_json::to_vec_pretty(&serde_json::Value::Object(root.clone()))?;
    rendered.push(b'\n');
    Ok(RuntimeHooksFile {
        contents: rendered,
        trust_entries,
    })
}

fn json_hook_group_is_codey_owned(group: &serde_json::Value) -> bool {
    group
        .get("hooks")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|handlers| {
            handlers.iter().any(|handler| {
                ["command", "commandWindows", "command_windows"]
                    .into_iter()
                    .filter_map(|key| handler.get(key).and_then(serde_json::Value::as_str))
                    .any(hook_command_is_codey_owned)
            })
        })
}

#[allow(clippy::too_many_arguments)]
fn build_isolated_runtime_overrides(
    effective: &DocumentMut,
    runtime_agents: &[RuntimeAgentRegistration],
    fastctx_namespace: Option<&str>,
    provider_id: Option<&str>,
    hook_trust_entries: &[RuntimeHookTrustEntry],
    scope_guard: bool,
    stream_max_retries: u32,
) -> Result<Vec<String>> {
    let mut overrides = Vec::new();
    let retry_provider_id = effective
        .get("model_provider")
        .and_then(Item::as_str)
        .or_else(|| {
            let profile = effective.get("profile").and_then(Item::as_str)?;
            effective
                .get("profiles")
                .and_then(Item::as_table_like)
                .and_then(|profiles| profiles.get(profile))
                .and_then(Item::as_table_like)
                .and_then(|profile| profile.get("model_provider"))
                .and_then(Item::as_str)
        })
        .unwrap_or("openai");
    // 选中内置 Provider 时不能下发 `model_providers.<id>.*`：Codex 在加载配置
    // 阶段就会以「reserved built-in provider IDs」为由退出，app-server 随之
    // 启动失败，因此这类覆盖必须整条跳过，由 Codex 自身默认值接管。
    if provider_id.is_none() && !RESERVED_BUILTIN_PROVIDER_IDS.contains(&retry_provider_id) {
        let provider_segment =
            codex_config_override_bare_segment(retry_provider_id, "Codex Provider ID")?;
        push_runtime_override_value(
            &mut overrides,
            &format!("model_providers.{provider_segment}.stream_max_retries"),
            &Value::from(stream_max_retries as i64),
        );
    }
    push_required_document_override(
        &mut overrides,
        effective,
        &["desktop", "enabled-reasoning-efforts"],
        "desktop.enabled-reasoning-efforts",
    )?;
    push_required_document_override(
        &mut overrides,
        effective,
        &["model_reasoning_effort"],
        "model_reasoning_effort",
    )?;
    push_required_document_override(&mut overrides, effective, &["service_tier"], "service_tier")?;

    if provider_id.is_some() {
        push_required_document_override(
            &mut overrides,
            effective,
            &["model_provider"],
            "model_provider",
        )?;
    }
    push_document_override(&mut overrides, effective, &["model"], "model")?;

    // Include a preserved user catalog too, so child model validation and
    // runtime catalog detection use the same effective source as Codex.
    push_document_override(
        &mut overrides,
        effective,
        &["model_catalog_json"],
        "model_catalog_json",
    )?;

    // 原生压缩与网关摘要共用本地网关，上游凭据不进入 Codex 配置。
    let router_overrides_start = overrides.len();
    for provider_id in local_router::ROUTER_PROVIDER_IDS
        .into_iter()
        .filter(|_| provider_id.is_some())
    {
        let provider_segment =
            codex_config_override_bare_segment(provider_id, "Codex Provider ID")?;
        for field in [
            "name",
            "base_url",
            "wire_api",
            "requires_openai_auth",
            "supports_websockets",
            "http_headers",
        ] {
            push_required_document_override(
                &mut overrides,
                effective,
                &["model_providers", provider_id, field],
                &format!("model_providers.{provider_segment}.{field}"),
            )?;
        }
        push_document_override(
            &mut overrides,
            effective,
            &["model_providers", provider_id, "experimental_bearer_token"],
            &format!("model_providers.{provider_segment}.experimental_bearer_token"),
        )?;
        push_runtime_override_value(
            &mut overrides,
            &format!("model_providers.{provider_segment}.capabilities.remote_compaction"),
            &Value::from("v2"),
        );
        push_runtime_override_value(
            &mut overrides,
            &format!("model_providers.{provider_segment}.stream_max_retries"),
            &Value::from(stream_max_retries as i64),
        );
        push_runtime_override_value(
            &mut overrides,
            &format!("model_providers.{provider_segment}.stream_idle_timeout_ms"),
            &Value::from(local_router::COMPACTION_CLIENT_STREAM_IDLE_TIMEOUT.as_millis() as i64),
        );
    }
    // 已发布的会话仍可能绑定到旧的压缩 Provider。仅在本次路由运行中
    // 为它配置同一个回环网关；新会话仍只选 codey_router。
    let prefix = format!("model_providers.{}.", local_router::ROUTER_PROVIDER_ID);
    let legacy_overrides: Vec<_> = overrides[router_overrides_start..]
        .iter()
        .filter_map(|entry| entry.strip_prefix(&prefix))
        .map(|entry| {
            format!(
                "model_providers.{}.{entry}",
                local_router::REMOTE_COMPACTION_PROVIDER_ID
            )
        })
        .collect();
    overrides.extend(legacy_overrides);

    if fastctx_namespace.is_some() {
        for (path, key) in [
            (
                &["mcp_servers", CODEY_FASTCTX_SERVER_ID, "command"][..],
                "mcp_servers.codey_fastctx.command",
            ),
            (
                &["mcp_servers", CODEY_FASTCTX_SERVER_ID, "args"][..],
                "mcp_servers.codey_fastctx.args",
            ),
            (
                &[
                    "mcp_servers",
                    CODEY_FASTCTX_SERVER_ID,
                    "startup_timeout_sec",
                ][..],
                "mcp_servers.codey_fastctx.startup_timeout_sec",
            ),
            (
                &["mcp_servers", CODEY_FASTCTX_SERVER_ID, "tool_timeout_sec"][..],
                "mcp_servers.codey_fastctx.tool_timeout_sec",
            ),
            (
                &[
                    "mcp_servers",
                    CODEY_FASTCTX_SERVER_ID,
                    "env",
                    "FASTCTX_TOKEN_BUDGET",
                ][..],
                "mcp_servers.codey_fastctx.env.FASTCTX_TOKEN_BUDGET",
            ),
            (
                &[
                    "mcp_servers",
                    CODEY_FASTCTX_SERVER_ID,
                    "env",
                    "FASTCTX_GREP_TOKEN_BUDGET",
                ][..],
                "mcp_servers.codey_fastctx.env.FASTCTX_GREP_TOKEN_BUDGET",
            ),
            (
                &[
                    "mcp_servers",
                    CODEY_FASTCTX_SERVER_ID,
                    "env",
                    "FASTCTX_GLOB_TOKEN_BUDGET",
                ][..],
                "mcp_servers.codey_fastctx.env.FASTCTX_GLOB_TOKEN_BUDGET",
            ),
            (&["tool_output_token_limit"][..], "tool_output_token_limit"),
        ] {
            push_required_document_override(&mut overrides, effective, path, key)?;
        }
        push_document_override(
            &mut overrides,
            effective,
            &["features", "code_mode", "direct_only_tool_namespaces"],
            "features.code_mode.direct_only_tool_namespaces",
        )?;
    }

    // Keep the cleaned value authoritative over historical Codey guidance
    // that may still sit in the user's `developer_instructions`.
    if fastctx_namespace.is_some() || !runtime_agents.is_empty() {
        push_document_override(
            &mut overrides,
            effective,
            &["developer_instructions"],
            "developer_instructions",
        )?;
    }

    if !runtime_agents.is_empty() {
        if fastctx_namespace.is_none() {
            push_document_override(
                &mut overrides,
                effective,
                &["features", "code_mode", "direct_only_tool_namespaces"],
                "features.code_mode.direct_only_tool_namespaces",
            )?;
        }
        for (path, key) in [
            (&["agents", "enabled"][..], "agents.enabled"),
            (
                &["agents", "max_concurrent_threads_per_session"][..],
                "agents.max_concurrent_threads_per_session",
            ),
            (
                &["agents", "default_subagent_model"][..],
                "agents.default_subagent_model",
            ),
            (
                &["agents", "default_subagent_reasoning_effort"][..],
                "agents.default_subagent_reasoning_effort",
            ),
            (
                &["features", "multi_agent_v2", "enabled"][..],
                "features.multi_agent_v2.enabled",
            ),
            (
                &["features", "multi_agent_v2", "wait_agent_enabled"][..],
                "features.multi_agent_v2.wait_agent_enabled",
            ),
            (
                &["features", "multi_agent_v2", "hide_spawn_agent_metadata"][..],
                "features.multi_agent_v2.hide_spawn_agent_metadata",
            ),
            (
                &[
                    "features",
                    "multi_agent_v2",
                    "expose_spawn_agent_model_overrides",
                ][..],
                "features.multi_agent_v2.expose_spawn_agent_model_overrides",
            ),
            (
                &["features", "multi_agent_v2", "tool_namespace"][..],
                "features.multi_agent_v2.tool_namespace",
            ),
            (
                &["features", "multi_agent_v2", "min_wait_timeout_ms"][..],
                "features.multi_agent_v2.min_wait_timeout_ms",
            ),
            (
                &["features", "multi_agent_v2", "default_wait_timeout_ms"][..],
                "features.multi_agent_v2.default_wait_timeout_ms",
            ),
            (
                &["features", "multi_agent_v2", "max_wait_timeout_ms"][..],
                "features.multi_agent_v2.max_wait_timeout_ms",
            ),
            (
                &["features", "multi_agent_v2", "root_agent_usage_hint_text"][..],
                "features.multi_agent_v2.root_agent_usage_hint_text",
            ),
            (
                &["features", "multi_agent_v2", "multi_agent_mode_hint_text"][..],
                "features.multi_agent_v2.multi_agent_mode_hint_text",
            ),
        ] {
            push_required_document_override(&mut overrides, effective, path, key)?;
        }
        if fastctx_namespace.is_some() {
            push_required_document_override(
                &mut overrides,
                effective,
                &[
                    "features",
                    "multi_agent_v2",
                    "subagent_developer_instructions",
                ],
                "features.multi_agent_v2.subagent_developer_instructions",
            )?;
        }
        for registration in runtime_agents {
            push_runtime_override_value(
                &mut overrides,
                &format!("agents.{}.config_file", registration.role),
                &Value::from(registration.config_file.to_string_lossy().into_owned()),
            );
            push_runtime_override_value(
                &mut overrides,
                &format!("agents.{}.description", registration.role),
                &Value::from(registration.description.as_str()),
            );
        }
    }
    if !hook_trust_entries.is_empty() {
        push_required_document_override(
            &mut overrides,
            effective,
            &["features", "hooks"],
            "features.hooks",
        )?;
        let expected_hook_count = if runtime_agents.is_empty() {
            usize::from(fastctx_namespace.is_some())
        } else {
            SUBAGENT_GATE_HOOKS.len()
        } + usize::from(scope_guard) * SCOPE_GUARD_HOOKS.len();
        anyhow::ensure!(
            hook_trust_entries.len() == expected_hook_count,
            "Codey Hook 信任项不完整"
        );
        push_runtime_hook_trust_override(&mut overrides, hook_trust_entries);
    }
    if provider_id.is_some() {
        for id in local_router::ROUTER_PROVIDER_IDS {
            validate_runtime_router_overrides(&overrides, id)?;
        }
    }
    Ok(overrides)
}

fn push_runtime_hook_trust_override(
    overrides: &mut Vec<String>,
    hook_trust_entries: &[RuntimeHookTrustEntry],
) {
    // Codex 按点号拆分 -c 的键，不识别带引号的路径段。将路径放在
    // TOML 值中；配置层按表递归合并，保留用户的其他状态及 enabled 字段。
    let mut states = InlineTable::new();
    for entry in hook_trust_entries {
        let mut state = InlineTable::new();
        state.insert("trusted_hash", Value::from(entry.trusted_hash.as_str()));
        states.insert(&entry.state_key, Value::InlineTable(state));
    }
    push_runtime_override_value(overrides, "hooks.state", &Value::InlineTable(states));
}

fn document_item_at<'a>(document: &'a DocumentMut, path: &[&str]) -> Option<&'a Item> {
    let (first, rest) = path.split_first()?;
    let mut current = document.get(first)?;
    for segment in rest {
        current = current.as_table_like()?.get(segment)?;
    }
    Some(current)
}

fn push_document_override(
    overrides: &mut Vec<String>,
    document: &DocumentMut,
    path: &[&str],
    key: &str,
) -> Result<()> {
    let Some(item) = document_item_at(document, path) else {
        return Ok(());
    };
    let value = item
        .as_value()
        .ok_or_else(|| anyhow::anyhow!("Codey 运行时覆盖项 {key} 必须是 TOML value"))?;
    push_runtime_override_value(overrides, key, value);
    Ok(())
}

fn push_required_document_override(
    overrides: &mut Vec<String>,
    document: &DocumentMut,
    path: &[&str],
    key: &str,
) -> Result<()> {
    anyhow::ensure!(
        document_item_at(document, path).is_some(),
        "Codey 必需运行时覆盖项缺失：{key}"
    );
    push_document_override(overrides, document, path, key)
}

fn push_runtime_override_value(overrides: &mut Vec<String>, key: &str, value: &Value) {
    let mut value = value.clone();
    value.decor_mut().clear();
    overrides.push(format!("{key}={value}"));
}

fn runtime_override_key(config: &str) -> &str {
    config
        .split_once('=')
        .map(|(key, _)| key)
        .unwrap_or(config)
        .trim()
}

fn validate_runtime_router_overrides(overrides: &[String], provider_id: &str) -> Result<()> {
    let provider_segment = codex_config_override_bare_segment(provider_id, "Codex Provider ID")?;
    let selected_router = overrides.iter().any(|entry| {
        runtime_override_key(entry) == "model_provider"
            && entry
                .split_once('=')
                .is_some_and(|(_, value)| value.trim() == toml_string_literal(provider_id))
    });
    if !selected_router
        && !overrides.iter().any(|entry| {
            runtime_override_key(entry) == format!("model_providers.{provider_segment}.name")
        })
    {
        return Ok(());
    }

    let required_keys = [
        format!("model_providers.{provider_segment}.name"),
        format!("model_providers.{provider_segment}.base_url"),
        format!("model_providers.{provider_segment}.wire_api"),
        format!("model_providers.{provider_segment}.requires_openai_auth"),
        format!("model_providers.{provider_segment}.supports_websockets"),
        format!("model_providers.{provider_segment}.http_headers"),
        format!("model_providers.{provider_segment}.capabilities.remote_compaction"),
    ];
    let missing = required_keys
        .iter()
        .filter(|key| {
            !overrides
                .iter()
                .any(|entry| runtime_override_key(entry) == key.as_str())
        })
        .cloned()
        .collect::<Vec<_>>();
    anyhow::ensure!(
        missing.is_empty(),
        "Codey 运行时 Provider 覆盖项不完整：model_provider 选择了 {provider_id}，但缺少 {}",
        missing.join(", ")
    );
    Ok(())
}

fn toml_string_literal(value: &str) -> String {
    Value::from(value).to_string()
}

/// Codex parses the key portion of `-c key=value` as a plain dotted path, not
/// as TOML. Quoting a path segment therefore makes the quote characters part
/// of the provider id and leaves the real provider undefined. Codey-owned ids
/// already use this bare-key character set; reject imported ids that cannot be
/// represented safely instead of launching Codex with a dangling provider.
fn codex_config_override_bare_segment<'a>(value: &'a str, label: &str) -> Result<&'a str> {
    anyhow::ensure!(
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "{label}「{value}」包含 Codex 临时配置路径不支持的字符"
    );
    Ok(value)
}

fn append_constraint_text(existing: &str, addition: &str) -> String {
    let existing = existing.trim();
    let addition = addition.trim();
    if addition.is_empty() || existing.contains(addition) {
        return existing.to_string();
    }
    if existing.is_empty() {
        addition.to_string()
    } else {
        format!("{existing}\n\n{addition}")
    }
}

fn enable_hooks_feature(doc: &mut DocumentMut) -> Result<()> {
    if doc.get("features").is_none() {
        doc["features"] = Item::Table(Table::new());
    }
    let features = doc
        .get_mut("features")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| anyhow::anyhow!("features 必须是 TOML table 或 inline table"))?;
    features.insert("hooks", value(true));
    Ok(())
}

fn hook_command_is_codey_owned(command: &str) -> bool {
    command.contains(crate::subagent_gate::HOOK_ARGUMENT)
        || command.contains(crate::fastctx_route_gate::HOOK_ARGUMENT)
        || command.contains(crate::scope_guard::HOOK_ARGUMENT)
}

fn local_router_provider_table(endpoint: &RuntimeRouterEndpoint) -> Table {
    let mut provider = Table::new();
    provider["name"] = value(LOCAL_ROUTER_PROVIDER_NAME);
    provider["base_url"] = value(endpoint.base_url.trim_end_matches('/'));
    provider["wire_api"] = value("responses");
    // Codex 把压缩协议绑定在 Provider 上。所有线路共用这一张表并统一声明
    // Responses 压缩协议，由网关按目标线路决定透传原生压缩还是生成等价摘要。
    let mut capabilities = Table::new();
    capabilities["remote_compaction"] = value("v2");
    provider["capabilities"] = Item::Table(capabilities);
    provider["requires_openai_auth"] = value(endpoint.requires_openai_auth);
    provider["supports_websockets"] = value(endpoint.supports_websockets);
    let mut headers = InlineTable::new();
    headers.insert(
        local_router::ROUTER_AUTH_HEADER,
        Value::from(endpoint.token.as_str()),
    );
    provider["http_headers"] = Item::Value(Value::InlineTable(headers));
    if !endpoint.requires_openai_auth {
        provider["experimental_bearer_token"] = value(endpoint.token.as_str());
    }
    provider
}

fn runtime_router_provider_tables(endpoint: &RuntimeRouterEndpoint) -> [(&'static str, Table); 1] {
    [(
        local_router::ROUTER_PROVIDER_ID,
        local_router_provider_table(endpoint),
    )]
}

pub(crate) fn runtime_model_catalog_path(
    home: &Path,
    use_codey_catalog: bool,
    contexts: Option<&BTreeMap<String, crate::config::ModelContextConfig>>,
    required_models: &crate::model_catalog::RequiredCatalogModels,
) -> Result<Option<PathBuf>> {
    let config_path = home.join("config.toml");
    let source = read_optional(&config_path)?.unwrap_or_default();
    let source = String::from_utf8(source).context("Codex 配置不是 UTF-8")?;
    let mut document = parse_document(&source)?;
    let desired = use_codey_catalog.then(|| home.join(crate::model_catalog::relative_path()));
    update_model_catalog_reference(&mut document, &config_path, desired.as_deref());
    let no_requirements = Default::default();
    resolved_runtime_model_catalog_path(
        &document,
        home,
        contexts,
        if use_codey_catalog {
            required_models
        } else {
            &no_requirements
        },
    )
}

fn resolved_runtime_model_catalog_path(
    document: &DocumentMut,
    home: &Path,
    contexts: Option<&BTreeMap<String, crate::config::ModelContextConfig>>,
    required_models: &crate::model_catalog::RequiredCatalogModels,
) -> Result<Option<PathBuf>> {
    let Some(source) = resolved_model_catalog_path(document, home) else {
        return Ok(None);
    };
    let empty = BTreeMap::new();
    let contexts = contexts.unwrap_or(&empty);
    if contexts.is_empty() && required_models.models.is_empty() {
        return Ok(Some(source));
    }
    if is_codey_owned_model_catalog_path(&source.to_string_lossy(), &home.join("config.toml")) {
        return Ok(Some(source));
    }
    crate::model_catalog::prepare_context_catalog_overlay(home, &source, contexts, required_models)
        .map(Some)
}

/// 已启用模型与预算分别处理；生成器合法省略的官方模型不强制补入。
pub(crate) fn runtime_required_catalog_models(
    config: &crate::config::CodeyConfig,
    home: &Path,
    use_codey_catalog: bool,
) -> crate::model_catalog::RequiredCatalogModels {
    if !config.local_router_enabled || !use_codey_catalog {
        return Default::default();
    }
    let (_, mut required) = config.runtime_catalog_models();
    let official = config
        .runtime_model_targets()
        .into_iter()
        .filter(|target| target.official)
        .map(|target| crate::model_id::key(&config.runtime_catalog_id_for_target(&target)))
        .collect::<std::collections::HashSet<_>>();
    if !official.is_empty() {
        let available = fs::read(home.join(crate::model_catalog::relative_path()))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|catalog| {
                catalog
                    .get("models")
                    .and_then(serde_json::Value::as_array)
                    .or_else(|| catalog.as_array())
                    .map(|models| {
                        models
                            .iter()
                            .filter_map(|model| {
                                model.get("slug").and_then(serde_json::Value::as_str)
                            })
                            .map(crate::model_id::key)
                            .collect::<std::collections::HashSet<_>>()
                    })
            });
        if let Some(available) = available {
            required.retain(|model| {
                let key = crate::model_id::key(model);
                !official.contains(&key) || available.contains(&key)
            });
        }
    }
    crate::model_catalog::RequiredCatalogModels {
        models: required,
        speed_overrides: config.user_catalog_speed_overrides(),
    }
}

/// 用本次生成的 Codey 目录验证兼容副本，不写入副本或用户配置。
pub(crate) fn validate_runtime_model_contexts(
    home: &Path,
    contexts: &BTreeMap<String, crate::config::ModelContextConfig>,
    required_models: &crate::model_catalog::RequiredCatalogModels,
) -> Result<()> {
    if contexts.is_empty() && required_models.models.is_empty() {
        return Ok(());
    }
    // 关闭 Codey 目录选择后，只会剩下用户自定义的目录引用。
    if let Some(source) = runtime_model_catalog_path(home, false, None, &Default::default())? {
        crate::model_catalog::render_context_catalog_overlay(
            home,
            &source,
            contexts,
            required_models,
        )?;
    }
    Ok(())
}

fn resolved_model_catalog_path(document: &DocumentMut, home: &Path) -> Option<PathBuf> {
    document
        .get("model_catalog_json")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(|path| {
            let path = Path::new(path);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                home.join(path)
            }
        })
}

fn update_model_catalog_reference(
    document: &mut DocumentMut,
    config_path: &Path,
    desired_codey_catalog: Option<&Path>,
) {
    let existing = document
        .get("model_catalog_json")
        .and_then(Item::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let existing_is_codey_owned =
        existing.is_some_and(|path| is_codey_owned_model_catalog_path(path, config_path));
    match (desired_codey_catalog, existing) {
        (Some(path), None) => {
            document["model_catalog_json"] = value(path.to_string_lossy().into_owned());
        }
        (Some(path), Some(_)) if existing_is_codey_owned => {
            document["model_catalog_json"] = value(path.to_string_lossy().into_owned());
        }
        (None, Some(_)) if existing_is_codey_owned => {
            document.as_table_mut().remove("model_catalog_json");
        }
        _ => {}
    }
}

fn is_codey_owned_model_catalog_path(path: &str, config_path: &Path) -> bool {
    let candidate = Path::new(path);
    let relative = Path::new(crate::model_catalog::relative_path());
    if candidate == relative {
        return true;
    }
    config_path
        .parent()
        .is_some_and(|parent| candidate == parent.join(relative))
}

fn parse_document(existing: &str) -> Result<DocumentMut> {
    if existing.trim().is_empty() {
        Ok(DocumentMut::new())
    } else {
        existing
            .parse::<DocumentMut>()
            .context("Codex config.toml TOML 解析失败")
    }
}

fn ensure_provider_table(doc: &mut DocumentMut) -> Result<()> {
    if doc
        .get("model_providers")
        .and_then(Item::as_table)
        .is_none()
    {
        doc["model_providers"] = Item::Table(Table::new());
    }
    doc["model_providers"]
        .as_table_mut()
        .map(|_| ())
        .ok_or_else(|| anyhow::anyhow!("model_providers 必须是 TOML table"))
}

fn ensure_root_table<'a>(doc: &'a mut DocumentMut, key: &str) -> Result<&'a mut Table> {
    if doc.get(key).is_none() {
        doc[key] = Item::Table(Table::new());
    }
    doc[key]
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("{key} 必须是 TOML table"))
}

fn document_string(doc: &DocumentMut) -> Result<String> {
    let mut result = doc.to_string();
    if !result.ends_with('\n') {
        result.push('\n');
    }
    Ok(result)
}

fn enable_desktop_reasoning_efforts(doc: &mut DocumentMut) -> Result<()> {
    if doc.get("desktop").and_then(Item::as_table).is_none() {
        doc["desktop"] = Item::Table(Table::new());
    }
    let desktop = doc["desktop"]
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("desktop 必须是 TOML table"))?;
    let mut efforts = Array::new();
    for effort in [
        "low",
        "medium",
        "high",
        "xhigh",
        "max",
        "ultra",
        "persistent",
    ] {
        efforts.push(effort);
    }
    desktop["enabled-reasoning-efforts"] = value(efforts);
    Ok(())
}

fn set_runtime_model_defaults(doc: &mut DocumentMut) {
    // 运行参数为新会话提供默认值，不写回用户配置。
    doc["model_reasoning_effort"] = value("medium");
    doc["service_tier"] = value("default");
}

fn remove_model_selection(doc: &mut DocumentMut) {
    doc.as_table_mut().remove("model");
    let Some(profiles) = doc.get_mut("profiles").and_then(Item::as_table_mut) else {
        return;
    };
    for (_, profile) in profiles.iter_mut() {
        if let Some(profile) = profile.as_table_mut() {
            profile.remove("model");
        }
    }
}

fn set_model_selection(doc: &mut DocumentMut, default_model: Option<&str>) {
    remove_model_selection(doc);
    let Some(default_model) = default_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
    else {
        return;
    };
    doc["model"] = value(default_model);
}

#[cfg(test)]
fn root_key_string(contents: &str, key: &str) -> Option<String> {
    let doc = contents.parse::<DocumentMut>().ok()?;
    doc.get(key).and_then(Item::as_str).map(ToString::to_string)
}

const BACKUP_RETENTION_COUNT: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupBackupDirState {
    Cleanable {
        timestamp_ms: u128,
        files: Vec<(PathBuf, crate::fs_util::FileFingerprint)>,
        size_bytes: u64,
    },
    Protected {
        reason: String,
        size_bytes: u64,
        /// 仅受保留策略保护、用户确认后可以删除；恢复流程引用、锁占用或链接等情况为 false。
        overridable: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartupBackupScannedEntry {
    pub path: PathBuf,
    pub dir_name: String,
    pub state: StartupBackupDirState,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StartupBackupDeleteOutcome {
    Cleaned {
        freed_bytes: u64,
        removed_files: usize,
    },
    Skipped(String),
}

fn parse_startup_backup_dir_timestamp(path: &Path) -> Option<u128> {
    let name = path.file_name()?.to_str()?;
    let (timestamp, pid) = name.split_once('-')?;
    if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    timestamp.parse::<u128>().ok()
}

fn runtime_config_lock_contended(config_dir: &Path) -> bool {
    let lock_path = config_dir.join(CODEY_RUNTIME_CONFIG_LOCK_FILE);
    let Ok(meta) = fs::symlink_metadata(&lock_path) else {
        return false;
    };
    if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_file() {
        return true;
    }
    match OpenOptions::new()
        .read(true)
        .write(true)
        .create(false)
        .open(&lock_path)
    {
        Ok(file) => match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                false
            }
            Err(_) => true,
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
    }
}

fn collect_backup_tree_files(
    root: &Path,
    dir: &Path,
    files: &mut Vec<(PathBuf, crate::fs_util::FileFingerprint)>,
    total_bytes: &mut u64,
) -> Result<(), String> {
    let meta = crate::fs_util::ensure_managed_non_symlink_path(root, dir)
        .map_err(|error| format!("备份目录核验未通过：{error}"))?;
    if !meta.is_dir() {
        return Err("备份目标不是普通目录".to_string());
    }
    for entry in fs::read_dir(dir).map_err(|error| format!("读取备份子目录失败：{error}"))?
    {
        let entry = entry.map_err(|error| format!("读取备份目录项失败：{error}"))?;
        let path = entry.path();
        let entry_meta = fs::symlink_metadata(&path)
            .map_err(|error| format!("读取备份文件元数据失败：{error}"))?;
        if crate::fs_util::is_symlink_or_reparse_point(&entry_meta) {
            return Err(format!("备份目录包含符号链接：{}", path.display()));
        }
        if entry_meta.is_dir() {
            collect_backup_tree_files(root, &path, files, total_bytes)?;
        } else if entry_meta.is_file() {
            *total_bytes = total_bytes.saturating_add(entry_meta.len());
            files.push((
                path,
                crate::fs_util::FileFingerprint::from_metadata(&entry_meta),
            ));
        } else {
            return Err(format!("备份目录包含特殊文件：{}", path.display()));
        }
    }
    Ok(())
}

/// 纯只读扫描 `<config_dir>/codex-backups/`，核对最近 5 份保留策略与 `codex-lease.json` 引用。
pub(crate) fn inspect_startup_backups_at(
    config_dir: &Path,
    cancelled: &std::sync::atomic::AtomicBool,
) -> std::io::Result<Vec<StartupBackupScannedEntry>> {
    use std::sync::atomic::Ordering;

    let backup_root = config_dir.join("codex-backups");
    match fs::symlink_metadata(&backup_root) {
        Ok(meta) if crate::fs_util::is_symlink_or_reparse_point(&meta) => {
            return Ok(vec![StartupBackupScannedEntry {
                dir_name: "codex-backups".to_string(),
                path: backup_root,
                state: StartupBackupDirState::Protected {
                    reason: "启动备份根目录为符号链接，已拒绝跟随".to_string(),
                    size_bytes: 0,
                    overridable: false,
                },
            }]);
        }
        Ok(meta) if !meta.is_dir() => {
            return Ok(vec![StartupBackupScannedEntry {
                dir_name: "codex-backups".to_string(),
                path: backup_root,
                state: StartupBackupDirState::Protected {
                    reason: "启动备份路径不是普通目录".to_string(),
                    size_bytes: meta.len(),
                    overridable: false,
                },
            }]);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    }

    let marker = config_dir.join("codex-lease.json");
    let lock_busy = runtime_config_lock_contended(config_dir);
    let mut lease_unreadable = false;
    let mut referenced_backup: Option<PathBuf> = None;
    match fs::symlink_metadata(&marker) {
        Ok(meta) if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_file() => {
            lease_unreadable = true;
        }
        Ok(_) => match fs::read(&marker) {
            Ok(bytes) => match serde_json::from_slice::<RuntimeConfigLease>(&bytes) {
                Ok(lease) => {
                    referenced_backup = Some(lease.backup_dir);
                }
                Err(_) => {
                    lease_unreadable = true;
                }
            },
            Err(_) => {
                lease_unreadable = true;
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            lease_unreadable = true;
        }
    }
    let canonical_referenced = referenced_backup
        .as_ref()
        .and_then(|path| path.canonicalize().ok());

    struct ValidBackup {
        timestamp_ms: u128,
        dir_name: String,
        path: PathBuf,
        files: Vec<(PathBuf, crate::fs_util::FileFingerprint)>,
        size_bytes: u64,
    }

    let mut valid_backups = Vec::<ValidBackup>::new();
    let mut results = Vec::<StartupBackupScannedEntry>::new();

    for entry in fs::read_dir(&backup_root)? {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        let entry = entry?;
        let path = entry.path();
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if crate::fs_util::is_symlink_or_reparse_point(&meta) {
            results.push(StartupBackupScannedEntry {
                path,
                dir_name,
                state: StartupBackupDirState::Protected {
                    reason: "目录项为符号链接，已拒绝跟随".to_string(),
                    size_bytes: 0,
                    overridable: false,
                },
            });
            continue;
        }
        if !meta.is_dir() {
            results.push(StartupBackupScannedEntry {
                path,
                dir_name,
                state: StartupBackupDirState::Protected {
                    reason: "非启动配置备份目录，保留原状".to_string(),
                    size_bytes: meta.len(),
                    overridable: true,
                },
            });
            continue;
        }
        let Some(timestamp_ms) = parse_startup_backup_dir_timestamp(&path) else {
            results.push(StartupBackupScannedEntry {
                path,
                dir_name,
                state: StartupBackupDirState::Protected {
                    reason: "目录命名不属于已知启动配置备份格式".to_string(),
                    size_bytes: 0,
                    overridable: true,
                },
            });
            continue;
        };
        let mut files = Vec::new();
        let mut size_bytes = 0u64;
        match collect_backup_tree_files(config_dir, &path, &mut files, &mut size_bytes) {
            Ok(()) => {
                files.sort_by(|a, b| a.0.cmp(&b.0));
                valid_backups.push(ValidBackup {
                    timestamp_ms,
                    dir_name,
                    path,
                    files,
                    size_bytes,
                });
            }
            Err(reason) => {
                results.push(StartupBackupScannedEntry {
                    path,
                    dir_name,
                    state: StartupBackupDirState::Protected {
                        reason,
                        size_bytes,
                        overridable: false,
                    },
                });
            }
        }
    }

    valid_backups.sort_by(|a, b| {
        b.timestamp_ms
            .cmp(&a.timestamp_ms)
            .then_with(|| b.dir_name.cmp(&a.dir_name))
    });

    for (index, backup) in valid_backups.into_iter().enumerate() {
        let is_referenced = referenced_backup.as_deref() == Some(backup.path.as_path())
            || (canonical_referenced.is_some()
                && backup.path.canonicalize().ok() == canonical_referenced);
        let state = if lock_busy {
            StartupBackupDirState::Protected {
                reason: "运行时配置锁正在被占用，等待启动或修复任务结束".to_string(),
                size_bytes: backup.size_bytes,
                overridable: false,
            }
        } else if lease_unreadable {
            StartupBackupDirState::Protected {
                reason: "运行时租约文件无法解析，暂停清理以保护配置恢复能力".to_string(),
                size_bytes: backup.size_bytes,
                overridable: false,
            }
        } else if is_referenced {
            StartupBackupDirState::Protected {
                reason: "当前启动配置恢复流程仍依赖该副本".to_string(),
                size_bytes: backup.size_bytes,
                overridable: false,
            }
        } else if index < BACKUP_RETENTION_COUNT {
            StartupBackupDirState::Protected {
                reason: format!(
                    "属于最近保留的 {} 份启动配置备份（第 {} 新）",
                    BACKUP_RETENTION_COUNT,
                    index + 1
                ),
                size_bytes: backup.size_bytes,
                overridable: true,
            }
        } else {
            StartupBackupDirState::Cleanable {
                timestamp_ms: backup.timestamp_ms,
                files: backup.files,
                size_bytes: backup.size_bytes,
            }
        };
        results.push(StartupBackupScannedEntry {
            path: backup.path,
            dir_name: backup.dir_name,
            state,
        });
    }
    Ok(results)
}

fn remove_empty_dirs_bottom_up(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !crate::fs_util::is_symlink_or_reparse_point(&meta) && meta.is_dir() {
            remove_empty_dirs_bottom_up(&path)?;
        }
    }
    fs::remove_dir(dir)
}

/// 在持有运行时配置锁、且租约没有引用 `target` 时执行 `action`；用于手动删除受保留策略保护的备份。
pub(crate) fn with_startup_backup_unreferenced<T>(
    config_dir: &Path,
    target: &Path,
    action: impl FnOnce() -> T,
) -> Result<T, String> {
    let marker = config_dir.join("codex-lease.json");
    let _lock = RuntimeConfigLock::acquire_with_timeout(&marker, Duration::from_millis(500))
        .map_err(|_| "运行时配置锁正在使用中，已跳过".to_string())?;
    match fs::symlink_metadata(&marker) {
        Ok(meta) if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_file() => {
            return Err("运行时租约文件状态异常，已跳过".to_string());
        }
        Ok(_) => {
            let lease = fs::read(&marker)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<RuntimeConfigLease>(&bytes).ok())
                .ok_or_else(|| "运行时租约文件无法解析，已跳过".to_string())?;
            let canonical = target.canonicalize().ok();
            if lease.backup_dir == target
                || (canonical.is_some() && lease.backup_dir.canonicalize().ok() == canonical)
            {
                return Err("该启动配置备份已被恢复流程引用".to_string());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err("无法读取运行时租约文件，已跳过".to_string()),
    }
    Ok(action())
}

/// 在持有 `RuntimeConfigLock` 下重新核对租约引用、最近 5 份保留集与全部文件指纹后删除旧启动配置备份。
pub(crate) fn delete_verified_startup_backup_at(
    config_dir: &Path,
    backup_dir: &Path,
    expected_files: &[(PathBuf, crate::fs_util::FileFingerprint)],
) -> std::io::Result<StartupBackupDeleteOutcome> {
    let marker = config_dir.join("codex-lease.json");
    let _lock = match RuntimeConfigLock::acquire_with_timeout(&marker, Duration::from_millis(500)) {
        Ok(lock) => lock,
        Err(_) => {
            return Ok(StartupBackupDeleteOutcome::Skipped(
                "运行时配置锁正在使用中，已跳过该备份".to_string(),
            ));
        }
    };

    let backup_root = config_dir.join("codex-backups");
    if backup_dir.parent() != Some(backup_root.as_path())
        || parse_startup_backup_dir_timestamp(backup_dir).is_none()
    {
        return Ok(StartupBackupDeleteOutcome::Skipped(
            "目标不在受管启动配置备份目录内".to_string(),
        ));
    }
    match crate::fs_util::ensure_managed_non_symlink_path(config_dir, backup_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Ok(StartupBackupDeleteOutcome::Skipped(
                "备份路径已不再是普通目录".to_string(),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StartupBackupDeleteOutcome::Skipped(
                "该启动配置备份已不存在".to_string(),
            ));
        }
        Err(error) => {
            return Ok(StartupBackupDeleteOutcome::Skipped(format!(
                "路径核验未通过：{error}"
            )));
        }
    }

    match fs::symlink_metadata(&marker) {
        Ok(meta) if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_file() => {
            return Ok(StartupBackupDeleteOutcome::Skipped(
                "运行时租约文件状态异常，已跳过清理".to_string(),
            ));
        }
        Ok(_) => match fs::read(&marker)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<RuntimeConfigLease>(&bytes).ok())
        {
            Some(lease) => {
                let same = lease.backup_dir == backup_dir
                    || (lease.backup_dir.canonicalize().ok() == backup_dir.canonicalize().ok()
                        && backup_dir.canonicalize().is_ok());
                if same {
                    return Ok(StartupBackupDeleteOutcome::Skipped(
                        "该启动配置备份已被恢复流程引用".to_string(),
                    ));
                }
            }
            None => {
                return Ok(StartupBackupDeleteOutcome::Skipped(
                    "运行时租约文件无法解析，已保护启动备份".to_string(),
                ));
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return Ok(StartupBackupDeleteOutcome::Skipped(
                "无法读取运行时租约文件，已跳过清理".to_string(),
            ));
        }
    }

    let mut current_valid = Vec::<(u128, String, PathBuf)>::new();
    for entry in fs::read_dir(&backup_root)? {
        let entry = entry?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if crate::fs_util::is_symlink_or_reparse_point(&meta) || !meta.is_dir() {
            continue;
        }
        if let Some(ts) = parse_startup_backup_dir_timestamp(&path) {
            current_valid.push((ts, entry.file_name().to_string_lossy().into_owned(), path));
        }
    }
    current_valid.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    if current_valid
        .iter()
        .take(BACKUP_RETENTION_COUNT)
        .any(|(_, _, path)| path == backup_dir)
    {
        return Ok(StartupBackupDeleteOutcome::Skipped(
            "该副本当前位于最近 5 份保留窗口内，已跳过".to_string(),
        ));
    }

    let mut actual_files = Vec::new();
    let mut _total = 0u64;
    if let Err(reason) =
        collect_backup_tree_files(config_dir, backup_dir, &mut actual_files, &mut _total)
    {
        return Ok(StartupBackupDeleteOutcome::Skipped(reason));
    }
    actual_files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut expected_sorted = expected_files.to_vec();
    expected_sorted.sort_by(|a, b| a.0.cmp(&b.0));
    if actual_files != expected_sorted {
        return Ok(StartupBackupDeleteOutcome::Skipped(
            "扫描后该启动配置备份内容已发生变化".to_string(),
        ));
    }

    let mut freed_bytes = 0u64;
    let mut removed_files = 0usize;
    for (file_path, expected_fp) in &expected_sorted {
        let meta = crate::fs_util::ensure_managed_non_symlink_path(config_dir, file_path)?;
        if crate::fs_util::FileFingerprint::from_metadata(&meta) != *expected_fp {
            return Ok(StartupBackupDeleteOutcome::Skipped(
                "删除前复核发现备份文件已变化".to_string(),
            ));
        }
        fs::remove_file(file_path)?;
        freed_bytes = freed_bytes.saturating_add(meta.len());
        removed_files += 1;
    }
    remove_empty_dirs_bottom_up(backup_dir)?;
    Ok(StartupBackupDeleteOutcome::Cleaned {
        freed_bytes,
        removed_files,
    })
}

/// Best-effort retention for the launch backup root: keeps the newest few
/// `{timestamp}-{pid}` run directories plus any directory a live lease still
/// references, so crash recovery always finds its snapshot while stale runs
/// stop accumulating forever.
fn prune_stale_backup_dirs(backup_root: &Path, marker: &Path) {
    let protected = fs::read_to_string(marker)
        .ok()
        .and_then(|contents| serde_json::from_str::<RuntimeConfigLease>(&contents).ok())
        .map(|lease| lease.backup_dir);
    // Lease backup directories are named `<timestamp>-<pid>`; anything else in
    // the root (or the directory the live lease still points at) is left alone.
    crate::fs_util::prune_dirs(backup_root, BACKUP_RETENTION_COUNT, |path| {
        if protected.as_deref() == Some(path) {
            return None;
        }
        let name = path.file_name()?.to_str()?;
        let (timestamp, pid) = name.split_once('-')?;
        if pid.is_empty() || !pid.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        timestamp.parse::<u128>().ok()
    });
}

#[cfg(test)]
mod tests;
