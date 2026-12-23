//! 本地 Olem 由用户或原安装渠道维护。检测只读文件，明确选择后才做 MCP 握手。
#[cfg(test)]
mod tests;
mod version;

pub(crate) use version::VersionInfo;

use super::{MCP_ARGS, Manager, install, policy};
use crate::commands::AppState;
use crate::config::{CodeyConfig, LocalOlem};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Selection {
    paths: Vec<PathBuf>,
    picked: Option<PathBuf>,
    verified: Option<LocalOlem>,
    versions: HashMap<PathBuf, version::Cached>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Discovery {
    paths: Vec<PathBuf>,
    versions: HashMap<PathBuf, VersionInfo>,
    minimum: String,
    before: String,
    selected: Option<LocalOlem>,
    selected_error: Option<String>,
}

fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return false;
    }
    path.is_absolute()
}

fn native_path(path: &Path) -> Result<PathBuf> {
    ensure!(
        local_path(path) && path.to_str().is_some(),
        "请选择本机 Olem 的绝对路径"
    );
    let binary = path
        .canonicalize()
        .context("本地 Olem 不存在或无法访问，请重新选择")?;
    ensure!(local_path(&binary), "不支持网络目录中的 Olem");
    let meta = fs::metadata(&binary)?;
    ensure!(meta.is_file(), "请选择 Olem 可执行文件");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            meta.permissions().mode() & 0o111 != 0,
            "本地 Olem 缺少执行权限"
        );
    }
    let mut magic = [0; 4];
    fs::File::open(&binary)?
        .read_exact(&mut magic)
        .context("无法读取本地 Olem 程序")?;
    #[cfg(target_os = "macos")]
    let native = matches!(
        u32::from_be_bytes(magic),
        0xcffaedfe | 0xfeedfacf | 0xcafebabe | 0xcafebabf | 0xbebafeca | 0xbfbafeca
    );
    #[cfg(windows)]
    let native = &magic[..2] == b"MZ"
        && binary
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"));
    #[cfg(not(any(windows, target_os = "macos")))]
    let native = magic == *b"\x7fELF";
    ensure!(native, "请选择 Olem 原生可执行文件，不支持脚本或命令包装器");
    if let Ok(root) = super::root().canonicalize() {
        ensure!(
            !binary.starts_with(root),
            "该程序由 Codey 管理，请直接选择 Codey 管理"
        );
    }
    Ok(binary)
}

#[cfg(unix)]
fn nvm_bins(root: &Path) -> Vec<PathBuf> {
    if !local_path(root) {
        return Vec::new();
    }
    let Ok(versions) = fs::read_dir(root.join("versions/node")) else {
        return Vec::new();
    };
    let mut bins: Vec<_> = versions
        .flatten()
        .map(|dir| dir.path().join("bin"))
        .collect();
    bins.sort();
    bins
}

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::var_os("OLEM_INSTALL_DIR") {
        dirs.push(dir.into());
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    if let Some(base) = crate::directories::BaseDirs::new() {
        let home = base.home_dir();
        dirs.extend([home.join(".local/bin"), home.join(".cargo/bin")]);
        #[cfg(windows)]
        dirs.extend([
            base.data_local_dir().join("olem/bin"),
            base.data_dir().join("npm"),
            home.join("scoop/shims"),
        ]);
        #[cfg(unix)]
        {
            // 从桌面打开时，PATH 通常没有加载 nvm 当前的 Node 版本。
            let nvm = std::env::var_os("NVM_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".nvm"));
            dirs.extend([
                home.join(".npm-global/bin"),
                nvm.join("current/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ]);
            dirs.extend(nvm_bins(&nvm));
        }
    }
    dirs
}

// npm 入口是 .cjs 或 .cmd。只定位 @olemer 的平台程序，绝不经 shell 执行入口脚本。
fn npm_binaries(cli: &Path) -> Vec<PathBuf> {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let platform = if cfg!(windows) {
        format!("cli-win32-{arch}-msvc")
    } else {
        format!("cli-darwin-{arch}")
    };
    let mut files = vec![
        cli.join("node_modules/@olemer")
            .join(&platform)
            .join("bin")
            .join(install::BINARY),
    ];
    if let Some(scope) = cli.parent() {
        files.push(scope.join(platform).join("bin").join(install::BINARY));
    }
    files.push(cli.join("vendor").join(install::BINARY));
    files
}

// 用户可能直接选择 npm 安装时创建的入口。只返回对应包里的原生文件。
fn npm_cli(entry: &Path) -> Option<PathBuf> {
    let resolved = entry.canonicalize().ok()?;
    if resolved.ends_with("@olemer/cli/bin/olem.cjs") {
        return Some(resolved.parent()?.parent()?.to_owned());
    }
    #[cfg(windows)]
    if matches!(
        resolved
            .file_name()?
            .to_str()?
            .to_ascii_lowercase()
            .as_str(),
        "olem.cmd" | "olem.ps1"
    ) {
        return Some(resolved.parent()?.join("node_modules/@olemer/cli"));
    }
    None
}

#[cfg(any(windows, target_os = "macos", test))]
fn picked_binary(path: PathBuf) -> Result<PathBuf> {
    ensure!(local_path(&path), "请选择本机 Olem 的绝对路径");
    if let Some(cli) = npm_cli(&path) {
        return npm_binaries(&cli)
            .into_iter()
            .find(|binary| native_path(binary).is_ok())
            .context("未找到 npm 安装的 Olem 原生程序，请检查安装或直接选择可执行文件");
    }
    native_path(&path)?;
    Ok(path)
}

fn detect(dirs: Vec<PathBuf>, binary_override: Option<PathBuf>) -> Vec<PathBuf> {
    let mut visited = HashSet::new();
    let mut binaries = HashSet::new();
    let mut paths = Vec::new();
    let mut add = |path: PathBuf| {
        if let Ok(real) = native_path(&path)
            && binaries.insert(real)
        {
            paths.push(path);
        }
    };
    if let Some(path) = binary_override {
        add(path);
    }
    for dir in dirs {
        if !local_path(&dir) || !visited.insert(dir.clone()) {
            continue;
        }
        let direct = dir.join(install::BINARY);
        add(direct.clone());
        #[cfg(windows)]
        let cli = dir.join("node_modules/@olemer/cli");
        #[cfg(not(windows))]
        let Some(cli) = npm_cli(&direct) else {
            continue;
        };
        if cli.is_dir() {
            for path in npm_binaries(&cli) {
                add(path);
            }
        }
    }
    paths
}

pub(super) fn validated_path(local: &LocalOlem) -> Result<PathBuf> {
    ensure!(
        policy().version(&local.version).is_some(),
        "当前 Codey 不兼容已选的本地 Olem 版本"
    );
    let path = native_path(&local.path)?;
    ensure!(
        install::executable_hash(&path)? == local.sha256,
        "本地 Olem 文件已更改，请重新验证后使用"
    );
    Ok(path)
}

pub(crate) async fn discover(state: &AppState, draft: Option<LocalOlem>) -> Result<Discovery> {
    let saved = state.config.read().await.olem_local.clone();
    // 仅校验已保存或已通过握手的选择，不能根据前端传入的任意路径读文件。
    if let Some(local) = &draft {
        ensure!(
            saved.as_ref() == Some(local)
                || state.olem.selection().verified.as_ref() == Some(local),
            "本地 Olem 选择已变化，请重新选择并验证"
        );
    }
    let selected = draft.or_else(|| saved.clone());
    let (picked, cache) = {
        let selection = state.olem.selection();
        (selection.picked.clone(), selection.versions.clone())
    };
    let (result, cache) = tokio::task::spawn_blocking(move || {
        let binary = std::env::var_os("OLEM_BINARY_PATH").map(PathBuf::from);
        let paths = detect(search_dirs(), binary);
        let selected_error = selected
            .as_ref()
            .and_then(|local| validated_path(local).err())
            .map(|e| format!("{e:#}"));
        let mut versions = HashMap::new();
        let mut refreshed = HashMap::new();
        let candidates = paths
            .iter()
            .chain(picked.iter())
            .chain(selected.iter().chain(saved.iter()).map(|item| &item.path));
        for path in candidates {
            if versions.contains_key(path) || refreshed.contains_key(path) {
                continue;
            }
            if let Some(local) = selected
                .as_ref()
                .filter(|s| s.path == *path && selected_error.is_none())
                && let Some(info) = VersionInfo::verified(&local.version)
            {
                versions.insert(path.clone(), info);
            } else if let Some(entry) = version::inspect(path, cache.get(path)) {
                if let Some(info) = &entry.info {
                    versions.insert(path.clone(), info.clone());
                }
                refreshed.insert(path.clone(), entry);
            }
        }
        (
            Discovery {
                paths,
                versions,
                minimum: policy().minimum.to_string(),
                before: policy().before.to_string(),
                selected,
                selected_error,
            },
            refreshed,
        )
    })
    .await?;
    let mut selection = state.olem.selection();
    selection.paths.clone_from(&result.paths);
    selection.versions = cache;
    Ok(result)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn pick(state: &AppState) -> Result<Option<PathBuf>> {
    let path = tokio::task::spawn_blocking(|| {
        let dialog = rfd::FileDialog::new().set_title("选择本地 Olem 可执行文件");
        #[cfg(windows)]
        let dialog = dialog.add_filter("Olem 程序或 npm 入口", &["exe", "cmd", "ps1", "cjs"]);
        let Some(path) = dialog.pick_file() else {
            return Ok::<_, anyhow::Error>(None);
        };
        picked_binary(path).map(Some)
    })
    .await??;
    if path.is_some() {
        state.olem.selection().picked.clone_from(&path);
    }
    Ok(path)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) async fn pick(_: &AppState) -> Result<Option<PathBuf>> {
    anyhow::bail!("当前平台不支持本地 Olem")
}

async fn authorize_probe<'a>(
    state: &'a AppState,
    path: &Path,
) -> Result<tokio::sync::MutexGuard<'a, ()>> {
    let guard = state
        .olem
        .local_probe
        .try_lock()
        .context("正在验证本地 Olem")?;
    let saved = state.config.read().await.olem_local.clone();
    {
        let selection = state.olem.selection();
        ensure!(
            selection.paths.iter().any(|candidate| candidate == path)
                || selection.picked.as_deref() == Some(path)
                || selection.verified.as_ref().is_some_and(|s| s.path == path)
                || saved.as_ref().is_some_and(|s| s.path == path),
            "请先检测或选择本地 Olem 文件"
        );
    }
    Ok(guard)
}

pub(crate) async fn check_version(state: &AppState, path: PathBuf) -> Result<VersionInfo> {
    let _guard = authorize_probe(state, &path).await?;
    let (info, cache) = version::check(path.clone()).await?;
    state.olem.selection().versions.insert(path, cache);
    Ok(info)
}

pub(crate) async fn verify(state: &AppState, path: PathBuf) -> Result<LocalOlem> {
    let _guard = authorize_probe(state, &path).await?;
    let status = super::inspect().await?;
    ensure!(
        !status.user_configured && !status.detection_failed && !status.component.unsupported,
        "请先检查 Codex 中的 Olem 配置及系统支持情况"
    );
    let (path, binary, sha256) = tokio::task::spawn_blocking(move || -> Result<_> {
        let binary = native_path(&path)?;
        let hash = install::executable_hash(&binary)?;
        Ok((path, binary, hash))
    })
    .await??;
    let temp = tempfile::tempdir()?;
    let version = crate::codex_extensions::checked_stdio_version(
        &serde_json::json!({"command":binary,"args":MCP_ARGS}),
        temp.path().to_owned(),
        &policy().required_tools,
    )
    .await
    .context("本地 Olem 兼容性检查失败")?;
    ensure!(
        policy().version(&version).is_some(),
        "本地 Olem v{version} 不兼容，需要 {} 至 {} 之前的正式版",
        policy().minimum,
        policy().before
    );
    let local = LocalOlem {
        path,
        version,
        sha256,
    };
    state.olem.selection().verified = Some(local.clone());
    Ok(local)
}

impl Manager {
    fn selection(&self) -> std::sync::MutexGuard<'_, Selection> {
        self.local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) async fn validate_choice(
        &self,
        previous: &CodeyConfig,
        next: &CodeyConfig,
        status: &crate::codex_config::OlemStatus,
    ) -> Result<()> {
        let changed = previous.olem_local != next.olem_local;
        if !changed && (!next.olem_enabled || previous.olem_enabled) {
            return Ok(());
        }
        if let Some(local) = &next.olem_local {
            if changed {
                ensure!(
                    self.selection().verified.as_ref() == Some(local),
                    "请先验证选择的本地 Olem 程序"
                );
            }
            let local = local.clone();
            tokio::task::spawn_blocking(move || validated_path(&local)).await??;
        } else if next.olem_enabled {
            ensure!(
                status.can_enable(),
                "请确认 Codey 管理的 Olem 已安装且没有外部配置冲突"
            );
        }
        if next.olem_enabled {
            ensure!(
                !status.user_configured
                    && !status.detection_failed
                    && !status.component.unsupported,
                "Codex 的 Olem 配置已变化，请重新检查"
            );
        }
        Ok(())
    }
}
