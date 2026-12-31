//! Codey 管理的可选 Olem 组件。安装和检查均独立于主程序的更新与运行配置事务。
mod install;
pub(crate) mod local;
mod release;

use crate::codex_config::{OlemStatus, codex_home, olem_status};
use crate::commands::AppState;
use crate::fs_util::{atomic_write_private, read_bounded, timestamp_secs};
use crate::semver::Version;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use install::{current, version_from_path};

pub(crate) fn launch_path(selected: Option<&crate::config::LocalOlem>) -> Result<Option<PathBuf>> {
    match selected {
        Some(local) => local::validated_path(local).map(Some),
        None => Ok(current(&root())?.map(|installed| installed.path)),
    }
}
pub(crate) const MCP_ARGS: [&str; 6] = ["mcp", "--global", "--host", "codex", "--mode", "full"];
const CHECK_INTERVAL: u64 = 24 * 60 * 60;

struct Compatibility {
    minimum: Version,
    before: Version,
    required_tools: Vec<&'static str>,
}

fn policy() -> &'static Compatibility {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Manifest<'a> {
        minimum: &'a str,
        before: &'a str,
        required_tools: Vec<&'a str>,
    }
    static POLICY: OnceLock<Compatibility> = OnceLock::new();
    POLICY.get_or_init(|| {
        let manifest: Manifest =
            serde_json::from_str(include_str!("../../resources/olem-compatibility.json"))
                .expect("Olem compatibility manifest");
        Compatibility {
            minimum: manifest.minimum.parse().unwrap(),
            before: manifest.before.parse().unwrap(),
            required_tools: manifest.required_tools,
        }
    })
}

pub(crate) fn root() -> PathBuf {
    codey_runtime_core::paths::default_app_state_dir().join("olem")
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ComponentStatus {
    pub(crate) unsupported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) running_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_version: Option<String>,
    pub(crate) installing: bool,
    checking: bool,
    downloaded_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) install_error: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct LastCheck {
    at: u64,
    version: String,
    sha256: String,
}

fn last_check(root: &Path) -> Option<LastCheck> {
    // 仅用于限频和提示版本，安装前独立获取正式发布信息。
    let data = read_bounded(&root.join("check.json"), 4096).ok()?;
    serde_json::from_slice(&data).ok()
}

pub(crate) fn installed_status(root: &Path, running: Option<&Path>, status: &mut OlemStatus) {
    status.component.unsupported = release::target().is_none();
    status.component.running_version = running.and_then(|path| version_from_path(root, path));
    match current(root) {
        Ok(Some(installation)) => {
            if let Some(check) = last_check(root)
                && policy().version(&check.version) > policy().version(&installation.version)
            {
                status.component.latest_version = Some(check.version);
            }
            status.version = Some(installation.version);
            status.available = true;
        }
        Ok(None) => (),
        Err(error) => status.component.install_error = Some(format!("{error:#}")),
    }
}

#[derive(Default)]
struct Activity {
    active: Option<OlemStatus>,
    removing: bool,
    error: Option<String>,
}

pub(crate) struct RemoveGuard<'a>(&'a Manager);

impl RemoveGuard<'_> {
    pub(crate) fn mark_external_config_changed(&self) {
        self.0
            .external_config_changed
            .store(true, Ordering::Release);
    }
}

impl Drop for RemoveGuard<'_> {
    fn drop(&mut self) {
        self.0.activity().removing = false;
    }
}

#[derive(Default)]
pub(crate) struct Manager {
    activity: Mutex<Activity>,
    pending_restart: AtomicBool,
    external_config_changed: AtomicBool,
    local: Mutex<local::Selection>,
    local_probe: tokio::sync::Mutex<()>,
}

pub(crate) enum Action {
    Check,
    Install(Option<String>),
}

impl Manager {
    pub(crate) fn begin_removal(&self) -> Result<RemoveGuard<'_>> {
        let mut task = self.activity();
        ensure!(
            task.active.is_none() && !task.removing,
            "Olem 操作正在进行中，请等待当前操作完成"
        );
        task.removing = true;
        Ok(RemoveGuard(self))
    }

    fn activity(&self) -> std::sync::MutexGuard<'_, Activity> {
        self.activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn requires_restart(&self, managed_enabled: bool) -> bool {
        // 外部配置由 Codex 在启动时加载，与 Codey 管理的组件是否启用无关。
        self.external_config_changed.load(Ordering::Acquire)
            || (managed_enabled && self.pending_restart())
    }

    fn pending_restart(&self) -> bool {
        self.pending_restart.load(Ordering::Acquire)
    }

    fn clear_pending_restart(&self) {
        self.pending_restart.store(false, Ordering::Release);
    }

    pub(crate) fn decorate(&self, mut status: OlemStatus) -> OlemStatus {
        let task = self.activity();
        if let Some(active) = &task.active {
            status.component = active.component.clone();
        } else if let Some(error) = &task.error {
            status.component.install_error = Some(error.clone());
        }
        status
    }

    fn progress(&self, downloaded: u64, total: Option<u64>) {
        if let Some(active) = self.activity().active.as_mut() {
            active.component.downloaded_bytes = downloaded;
            active.component.total_bytes = total;
        }
    }
}

async fn inspect() -> Result<OlemStatus> {
    tokio::task::spawn_blocking(|| olem_status(codex_home())).await?
}

pub(crate) async fn status(state: &AppState) -> Result<OlemStatus> {
    // 进度轮询复用操作开始时的状态，避免每半秒遍历所有受信任项目。
    if let Some(active) = state.olem.activity().active.clone() {
        return Ok(active);
    }
    Ok(state.olem.decorate(inspect().await?))
}

pub(crate) async fn remove(state: &Arc<AppState>) -> Result<OlemStatus> {
    let _remove_guard = state.olem.begin_removal()?;
    ensure!(
        !state.config.read().await.managed_olem_enabled(),
        "请先关闭 Codey 管理的 Olem 并保存设置"
    );
    tokio::task::spawn_blocking(|| {
        let root = root();
        let metadata = match std::fs::symlink_metadata(&root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            metadata.is_dir() && !crate::fs_util::is_symlink_or_reparse_point(&metadata),
            "Olem 安装目录不能是链接或普通文件"
        );
        let _lock = install::install_lock(&root)?;
        let status = olem_status(codex_home())?;
        install::remove_managed_locked(&root, &status)
    })
    .await??;
    state.olem.clear_pending_restart();
    state.olem.activity().error = None;
    Ok(state.olem.decorate(inspect().await?))
}

pub(crate) async fn start(state: &Arc<AppState>, action: Action) -> Result<OlemStatus> {
    // 手动切回 Codey 管理时允许首次下载，不能用独立更新流程更新本地程序。
    if !matches!(action, Action::Install(None)) {
        ensure!(
            state.config.read().await.olem_local.is_none(),
            "本地 Olem 请通过原安装渠道更新"
        );
    }
    let status = inspect().await?;
    begin(state, status, action, false)
}

fn begin(
    state: &Arc<AppState>,
    mut status: OlemStatus,
    action: Action,
    automatic: bool,
) -> Result<OlemStatus> {
    let target = release::target().context("当前平台不支持 Olem")?;
    ensure!(
        status.configuration_allows_registration(),
        "存在外部 Olem 配置或无法确认配置，请检查 Codex 设置"
    );
    match &action {
        Action::Check => ensure!(status.available, "请先启用并安装 Olem"),
        Action::Install(Some(version)) => ensure!(
            status.available && status.component.latest_version.as_ref() == Some(version),
            "Olem 更新信息已变化，请重新检查更新"
        ),
        Action::Install(None) => ensure!(!status.available, "Olem 已安装，请先检查更新"),
    }
    status.component.install_error = None;
    status.component.installing = matches!(action, Action::Install(_));
    status.component.checking = matches!(action, Action::Check);
    {
        let mut task = state.olem.activity();
        ensure!(!task.removing, "Olem 操作正在进行中，请稍候");
        ensure!(task.active.is_none(), "Olem 操作正在进行中");
        task.active = Some(status.clone());
        task.error = None;
    }
    let installed = status.version.clone();
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let manager = Arc::clone(&state);
        let installing = matches!(action, Action::Install(_));
        let result = tokio::spawn(async move { run(&manager, action, target, installed).await })
            .await
            .map_err(anyhow::Error::from)
            .and_then(|r| r);
        if result.is_ok() && installing {
            state.olem.pending_restart.store(true, Ordering::Release);
        }
        let mut task = state.olem.activity();
        task.active = None;
        if let Err(error) = result {
            let message = format!("{error:#}");
            if automatic && !installing {
                crate::error_log::record_failure(
                    "olem_check_failed",
                    "check_olem_update",
                    message,
                    serde_json::json!({}),
                );
            } else {
                task.error = Some(message);
            }
        }
    });
    Ok(status)
}

async fn run(
    state: &AppState,
    action: Action,
    target: &'static str,
    installed: Option<String>,
) -> Result<()> {
    let root = root();
    let client = release::client().await?;
    let tag = release::latest_tag(&client).await?;
    // 本机已使用该正式版时只刷新检查时间。安装和更新始终重新取得官方校验值。
    if matches!(action, Action::Check)
        && let Some(ref version) = tag
        && let Some(mut previous) = last_check(&root)
        && installed.as_ref() == Some(&previous.version)
        && previous.version == version.to_string()
    {
        previous.at = timestamp_secs();
        return atomic_write_private(&root.join("check.json"), &serde_json::to_vec(&previous)?);
    }
    let candidate = release::resolve(&client, target, tag).await?;
    let version = candidate.version.to_string();
    let check = LastCheck {
        at: timestamp_secs(),
        version: version.clone(),
        sha256: candidate.sha256.clone(),
    };
    let Action::Install(requested) = action else {
        install::prepare_root(&root)?;
        atomic_write_private(&root.join("check.json"), &serde_json::to_vec(&check)?)?;
        return Ok(());
    };
    let _lock = install::install_lock(&root)?;
    if let Some(requested) = requested {
        let previous = last_check(&root).context("请重新检查 Olem 更新")?;
        ensure!(
            requested == version
                && previous.version == version
                && previous.sha256 == candidate.sha256,
            "Olem 发布信息已变化，请重新检查更新"
        );
    }
    let now = inspect().await?;
    ensure!(
        now.configuration_allows_registration(),
        "Olem 配置已变化，已取消安装"
    );
    if let Some(installed) = now.version {
        ensure!(
            policy()
                .version(&installed)
                .is_some_and(|v| v < candidate.version),
            "已有相同或更新的 Olem 版本"
        );
    }
    let bytes = release::download(&client, &candidate, |n, total| {
        state.olem.progress(n, total)
    })
    .await?;
    install::activate(root.clone(), candidate, bytes).await?;
    if let Err(error) = atomic_write_private(&root.join("check.json"), &serde_json::to_vec(&check)?)
    {
        crate::error_log::record_failure(
            "olem_check_cache_failed",
            "install_olem",
            format!("{error:#}"),
            serde_json::json!({}),
        );
    }
    Ok(())
}

// 升级前已启用的用户可能还没有独立组件。启动后再准备，离线时不阻塞 Codex。
pub(crate) fn after_launch(state: &Arc<AppState>, enabled: bool, generation: u64) {
    state.olem.clear_pending_restart();
    state
        .olem
        .external_config_changed
        .store(false, Ordering::Release);
    if !enabled || release::target().is_none() {
        return;
    }
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        loop {
            let Some(state) = weak.upgrade() else { return };
            if state.runtime_generation.load(Ordering::Acquire) != generation
                || !state.config.read().await.managed_olem_enabled()
            {
                return;
            }
            let Ok(status) = inspect().await else { return };
            if !status.configuration_allows_registration() {
                return;
            }
            let mut delay = CHECK_INTERVAL;
            if !status.available {
                let _ = begin(&state, status, Action::Install(None), true);
            } else {
                let age = last_check(&root())
                    .and_then(|c| timestamp_secs().checked_sub(c.at))
                    .unwrap_or(CHECK_INTERVAL);
                if age >= CHECK_INTERVAL {
                    let _ = begin(&state, status, Action::Check, true);
                } else {
                    delay -= age;
                }
            }
            drop(state);
            tokio::time::sleep(Duration::from_secs(delay)).await;
        }
    });
}

#[cfg(test)]
mod tests;
