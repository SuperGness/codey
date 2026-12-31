use super::{policy, release::Candidate};
use crate::fs_util::{
    atomic_write_private, ensure_managed_non_symlink_path, is_symlink_or_reparse_point,
    read_bounded,
};
use anyhow::{Context, Result, ensure};
use ring::digest::{self, SHA256};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

pub(super) const MAX_PROGRAM: u64 = 64 * 1024 * 1024;
const MAX_NOTICE: u64 = 2 * 1024 * 1024;
const CURRENT: &str = "current.json";
pub(super) const BINARY: &str = if cfg!(windows) { "olem.exe" } else { "olem" };

#[derive(Deserialize, Serialize, Debug)]
struct Receipt {
    directory: String,
    sha256: String,
}

pub(crate) struct Installed {
    pub(crate) version: String,
    pub(crate) path: PathBuf,
}

pub(crate) fn version_from_path(root: &Path, binary: &Path) -> Option<String> {
    let dir = binary.parent()?;
    if dir.parent()? != root || binary.file_name()? != BINARY {
        return None;
    }
    let (version, suffix) = dir
        .file_name()?
        .to_str()?
        .strip_prefix('v')?
        .split_once('-')?;
    if suffix.is_empty() || !suffix.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    policy().version(version).map(|v| v.to_string())
}

fn hex(value: digest::Digest) -> String {
    use std::fmt::Write;
    let mut result = String::with_capacity(64);
    for b in value.as_ref() {
        write!(result, "{b:02x}").unwrap();
    }
    result
}

pub(super) fn executable_hash(path: &Path) -> Result<String> {
    let mut hash = digest::Context::new(&SHA256);
    let mut file = File::open(path)?.take(MAX_PROGRAM + 1);
    let mut buf = [0; 65536];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    ensure!(file.limit() > 0, "Olem 可执行文件超出大小限制");
    Ok(hex(hash.finish()))
}

pub(crate) fn current(root: &Path) -> Result<Option<Installed>> {
    let pointer = root.join(CURRENT);
    match fs::symlink_metadata(&pointer) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    ensure_managed_non_symlink_path(root.parent().context("Olem 目录无效")?, &pointer)?;
    let receipt: Receipt =
        serde_json::from_slice(&read_bounded(&pointer, 4096)?).context("Olem 安装记录无效")?;
    let path = root.join(&receipt.directory).join(BINARY);
    let version = version_from_path(root, &path).context("已安装的 Olem 版本或路径不兼容")?;
    let meta = ensure_managed_non_symlink_path(root, &path).context("未找到已安装的 Olem")?;
    ensure!(
        meta.is_file() && (1..=MAX_PROGRAM).contains(&meta.len()),
        "Olem 文件无效"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(meta.permissions().mode() & 0o100 != 0, "Olem 缺少执行权限");
    }
    // 控制台设置可能连续保存。已核验且文件未变化时，不重复读取整个可执行文件。
    static VERIFIED: std::sync::Mutex<Option<(PathBuf, String, u64, std::time::SystemTime)>> =
        std::sync::Mutex::new(None);
    let key = (
        path.clone(),
        receipt.sha256.clone(),
        meta.len(),
        meta.modified()?,
    );
    let mut verified = VERIFIED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if verified.as_ref() != Some(&key) {
        ensure!(
            executable_hash(&path)? == receipt.sha256,
            "已安装的 Olem 校验失败，请重新安装"
        );
        *verified = Some(key);
    }
    Ok(Some(Installed { version, path }))
}

pub(super) fn prepare_root(root: &Path) -> Result<()> {
    ensure!(root.is_absolute(), "Olem 安装目录必须是绝对路径");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(root)?;
    let meta = fs::symlink_metadata(root)?;
    ensure!(
        meta.is_dir() && !is_symlink_or_reparse_point(&meta),
        "Olem 安装目录不能是链接"
    );
    Ok(())
}

pub(super) fn install_lock(root: &Path) -> Result<File> {
    prepare_root(root)?;
    let path = root.join("install.lock");
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
        Ok(_) => {
            ensure_managed_non_symlink_path(root, &path)?;
        }
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    lock.try_lock().context("另一个 Codey 实例正在安装 Olem")?;
    Ok(lock)
}

/// Removes every Codey-managed installation entry while retaining the lock
/// file used to serialize future installs. User-selected binaries live outside
/// this directory and are never touched here.
#[cfg(test)]
pub(super) fn remove_managed(root: &Path, status: &super::OlemStatus) -> Result<()> {
    ensure!(
        status.configuration_allows_registration(),
        "存在外部 Olem 配置或无法确认配置，已取消移除"
    );
    ensure!(
        status.component.running_version.is_none(),
        "当前 Codex 仍在使用 Olem，请先重启 Codex"
    );
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_dir() && !is_symlink_or_reparse_point(&metadata),
        "Olem 安装目录不能是链接或普通文件"
    );
    let _lock = install_lock(root)?;
    remove_managed_locked(root, status)
}

pub(super) fn remove_managed_locked(root: &Path, status: &super::OlemStatus) -> Result<()> {
    ensure!(
        status.configuration_allows_registration(),
        "存在外部 Olem 配置或无法确认配置，已取消移除"
    );
    ensure!(
        status.component.running_version.is_none(),
        "当前 Codex 仍在使用 Olem，请先重启 Codex"
    );
    let mut metadata_files = Vec::new();
    let mut other_entries = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let file_name = path.file_name().and_then(|name| name.to_str());
        if file_name == Some("install.lock") {
            continue;
        }
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            !is_symlink_or_reparse_point(&metadata),
            "Olem 安装目录包含链接，已停止移除：{}",
            path.display()
        );
        if matches!(file_name, Some(CURRENT) | Some("check.json")) {
            metadata_files.push((path, metadata.is_dir()));
        } else {
            other_entries.push((path, metadata.is_dir()));
        }
    }
    // 先移除指向文件再删版本目录，避免中途失败留下悬空记录。
    for (path, is_dir) in metadata_files.into_iter().chain(other_entries) {
        if is_dir {
            fs::remove_dir_all(&path)?;
        } else {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

// 只自行创建白名单文件，不使用压缩包提供的路径、权限或链接。
fn copy_entry(dir: &Path, name: &str, mut input: impl Read, size: u64, binary: &str) -> Result<()> {
    let limit = if name == binary {
        MAX_PROGRAM
    } else {
        MAX_NOTICE
    };
    ensure!(
        (1..=limit).contains(&size),
        "Olem 发布包中的 {name} 大小异常"
    );
    let mut file = File::create_new(dir.join(name))?;
    let n = std::io::copy(&mut input.by_ref().take(size + 1), &mut file)?;
    ensure!(n == size, "Olem 发布包中的 {name} 不完整");
    file.sync_all()?;
    Ok(())
}

pub(super) fn unpack(dir: &Path, target: &str, bytes: &[u8]) -> Result<()> {
    let windows = target.ends_with(".zip");
    let binary = if windows { "olem.exe" } else { "olem" };
    let required = [binary, "LICENSE", "THIRD_PARTY_NOTICES.md"];
    if windows {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
        for name in required {
            let entry = archive
                .by_name(name)
                .with_context(|| format!("Olem 发布包缺少 {name}"))?;
            ensure!(
                entry.is_file() && !entry.is_symlink(),
                "Olem 发布包包含无效文件 {name}"
            );
            let size = entry.size();
            copy_entry(dir, name, entry, size, binary)?;
        }
    } else {
        let reader = flate2::read::GzDecoder::new(bytes).take(MAX_PROGRAM + 8 * MAX_NOTICE);
        let mut archive = tar::Archive::new(reader);
        for entry in archive.entries()? {
            let entry = entry?;
            let Some(name) = required
                .iter()
                .find(|name| name.as_bytes() == entry.path_bytes().as_ref())
            else {
                continue;
            };
            ensure!(
                entry.header().entry_type().is_file(),
                "Olem 发布包包含无效文件 {name}"
            );
            let size = entry.size();
            copy_entry(dir, name, entry, size, binary)?;
        }
        for name in required {
            ensure!(dir.join(name).is_file(), "Olem 发布包缺少 {name}")
        }
    }
    Ok(())
}

fn stage(root: &Path, candidate: &Candidate, bytes: Vec<u8>) -> Result<(TempDir, Receipt)> {
    ensure!(
        candidate.size.is_none_or(|size| bytes.len() as u64 == size)
            && hex(digest::digest(&SHA256, &bytes)) == candidate.sha256,
        "Olem 发布包 SHA-256 校验失败"
    );
    let staging = tempfile::Builder::new()
        .prefix(&format!("v{}-", candidate.version))
        .tempdir_in(root)?;
    unpack(staging.path(), candidate.target, &bytes).context("解压 Olem 发布包失败")?;
    let binary = staging.path().join(BINARY);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    }
    let receipt = Receipt {
        directory: staging
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        sha256: executable_hash(&binary)?,
    };
    Ok((staging, receipt))
}

pub(super) async fn activate(root: PathBuf, candidate: Candidate, bytes: Vec<u8>) -> Result<()> {
    let version = candidate.version.to_string();
    let (staging, receipt) =
        tokio::task::spawn_blocking(move || stage(&root, &candidate, bytes)).await??;
    let binary = staging.path().join(BINARY);
    let config = serde_json::json!({"command":binary,"args":super::MCP_ARGS});
    crate::codex_extensions::verify_managed_stdio(
        &config,
        staging.path().to_owned(),
        &version,
        &policy().required_tools,
    )
    .await
    .context("Olem 兼容性检查失败")?;
    // 旧进程使用的目录保持不变。失败时 TempDir 只回收这次下载，成功后再原子切换指针。
    tokio::task::spawn_blocking(move || -> Result<()> {
        let root = staging.path().parent().context("Olem 安装目录无效")?;
        atomic_write_private(&root.join(CURRENT), &serde_json::to_vec(&receipt)?)?;
        let _ = staging.keep();
        Ok(())
    })
    .await?
}
