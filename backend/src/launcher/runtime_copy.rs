use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(any(windows, test))]
use std::time::SystemTime;

#[cfg(any(windows, test))]
use crate::fs_util::{FileFingerprint, ensure_managed_non_symlink_path};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub(crate) const WINDOWS_CLI_RUNTIME_FILES: [&str; 4] = [
    "codex.exe",
    "codex-code-mode-host.exe",
    "codex-windows-sandbox-setup.exe",
    "codex-command-runner.exe",
];

pub(crate) const STAGED_RUNTIME_MANIFEST: &str = ".codey-staged.json";
pub(crate) const STAGED_RUNTIME_MANIFEST_VERSION: u32 = 1;
const MAX_STAGED_MANIFEST_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StagedRuntimeFile {
    pub(crate) name: String,
    pub(crate) len: u64,
    pub(crate) source_modified_ms: Option<u64>,
    pub(crate) sha256: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct StagedRuntimeManifest {
    pub(crate) version: u32,
    pub(crate) files: Vec<StagedRuntimeFile>,
}

pub(crate) fn windows_local_app_data(value: Option<std::ffi::OsString>) -> Result<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        // 浏览器辅助进程可能过滤 LOCALAPPDATA；Windows 已知文件夹查询不依赖该变量。
        .or_else(|| {
            crate::directories::BaseDirs::new().map(|dirs| dirs.data_local_dir().to_path_buf())
        })
        .context("无法定位 Windows 本地应用数据目录，无法准备 Codex 用户运行目录")
}

pub(crate) fn windows_cli_runtime_cache_root() -> Option<PathBuf> {
    windows_local_app_data(std::env::var_os("LOCALAPPDATA"))
        .ok()
        .map(|local_app_data| local_app_data.join("Codey").join("codex-runtime"))
}

pub(crate) fn is_valid_runtime_copy_dir_name(name: &str) -> bool {
    let mut parts = name.splitn(2, '-');
    let hash = parts.next().unwrap_or_default();
    if hash.len() != 16 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return false;
    }
    if let Some(suffix) = parts.next()
        && (suffix.len() != 8 || !suffix.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return false;
    }
    true
}

pub(crate) fn read_staged_runtime_manifest(destination: &Path) -> Option<StagedRuntimeManifest> {
    let bytes = crate::fs_util::read_bounded(
        &destination.join(STAGED_RUNTIME_MANIFEST),
        MAX_STAGED_MANIFEST_BYTES,
    )
    .ok()?;
    serde_json::from_slice::<StagedRuntimeManifest>(&bytes).ok()
}

// 启动器和存储清理可能来自不同的进程。锁文件常驻根目录，不随任何一个副本一起移动。
pub(crate) fn lock_runtime_cache(root: &Path, timeout: Duration) -> Result<fs::File> {
    let path = root.join(".runtime.lock");
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options.open(&path).context("无法打开 Codex 运行副本锁")?;
    anyhow::ensure!(file.metadata()?.is_file(), "运行副本锁不是普通文件");
    crate::fs_util::acquire_exclusive_lock_with_timeout(
        &file,
        &path,
        timeout,
        Duration::from_millis(50),
        || "正在准备或清理 Codex 运行副本".to_string(),
        || "无法锁定 Codex 运行副本目录".to_string(),
    )?;
    Ok(file)
}

// 仅识别清单中登记的普通文件。自动清理中断后，目录中可能仅剩部分文件和清单。
fn runtime_files(path: &Path) -> Option<Vec<StagedRuntimeFile>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() || crate::fs_util::is_symlink_or_reparse_point(&meta) {
        return None;
    }
    let manifest = read_staged_runtime_manifest(path)?;
    if manifest.version != STAGED_RUNTIME_MANIFEST_VERSION
        || manifest.files.len() != WINDOWS_CLI_RUNTIME_FILES.len()
        || !WINDOWS_CLI_RUNTIME_FILES
            .iter()
            .all(|name| manifest.files.iter().any(|f| f.name == *name))
    {
        return None;
    }
    let mut files = Vec::new();
    for entry in fs::read_dir(path).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        if name == STAGED_RUNTIME_MANIFEST {
            continue;
        }
        let file = manifest.files.iter().find(|f| name == f.name.as_str())?;
        let meta = fs::symlink_metadata(entry.path()).ok()?;
        if !meta.is_file()
            || meta.len() != file.len
            || crate::fs_util::is_symlink_or_reparse_point(&meta)
        {
            return None;
        }
        files.push(file.clone());
    }
    Some(files)
}

pub(crate) fn is_complete_runtime_copy(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(is_valid_runtime_copy_dir_name)
        && runtime_files(path).is_some_and(|files| files.len() == WINDOWS_CLI_RUNTIME_FILES.len())
}

#[cfg(any(windows, test))]
pub(crate) fn touch_manifest_mtime(destination: &Path) {
    let manifest_path = destination.join(STAGED_RUNTIME_MANIFEST);
    let Ok(meta) = std::fs::symlink_metadata(&manifest_path) else {
        return;
    };
    if !meta.is_file() || crate::fs_util::is_symlink_or_reparse_point(&meta) {
        return;
    }
    let mut options = fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;
        options.access_mode(FILE_WRITE_ATTRIBUTES.0);
    }
    #[cfg(not(windows))]
    options.write(true);
    if let Ok(file) = options.open(&manifest_path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

#[cfg(windows)]
pub(crate) fn active_runtime_copy_keys() -> std::result::Result<HashSet<String>, String> {
    let processes = codey_runtime_core::windows_enumerate_processes()
        .map_err(|error| format!("无法检查 Codex 运行副本占用情况：{error}"))?;
    let mut keys = HashSet::new();
    for process in processes {
        let matches_runtime = WINDOWS_CLI_RUNTIME_FILES
            .iter()
            .any(|name| process.exe_file.eq_ignore_ascii_case(name));
        if !matches_runtime {
            continue;
        }
        // 提权或受保护进程可能无法读取完整路径；宁可失败关闭跳过清理，也不得误删在用副本。
        let Some(executable_path) = process.executable_path else {
            return Err("存在无法确认路径的 Codex 进程，已跳过运行副本清理".to_string());
        };
        if let Some(parent) = executable_path.parent() {
            keys.insert(crate::fs_util::windows_path_comparison_key(parent));
        }
    }
    Ok(keys)
}

#[cfg(not(windows))]
pub(crate) fn active_runtime_copy_keys() -> std::result::Result<HashSet<String>, String> {
    Ok(HashSet::new())
}

#[cfg(any(windows, test))]
pub(super) fn sha256_file(path: &Path) -> Result<String> {
    use crate::sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)
        .with_context(|| format!("读取 Codex 运行文件失败：{}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("校验 Codex 运行文件失败：{}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(any(windows, test))]
fn verified_prune_files(path: &Path) -> Result<Vec<(String, FileFingerprint)>> {
    let root = path.parent().context("运行副本缺少父目录")?;
    let fingerprint = |file: &Path| {
        ensure_managed_non_symlink_path(root, file)
            .map(|meta| FileFingerprint::from_metadata(&meta))
    };
    let manifest = fingerprint(&path.join(STAGED_RUNTIME_MANIFEST))?;
    let files = runtime_files(path).context("运行副本含有未登记或已修改的文件")?;
    let mut verified = Vec::with_capacity(files.len() + 1);
    for file in files {
        let source = path.join(&file.name);
        let before = fingerprint(&source)?;
        anyhow::ensure!(
            sha256_file(&source)? == file.sha256,
            "运行文件已修改：{}",
            file.name
        );
        verified.push((file.name, before));
    }
    verified.push((STAGED_RUNTIME_MANIFEST.to_string(), manifest));
    Ok(verified)
}

// 只删除复核过的文件，最后才删除清单，便于下次启动时核验并继续清理只读文件。
#[cfg(any(windows, test))]
fn remove_prune_files(path: &Path, files: &[(String, FileFingerprint)]) -> Result<()> {
    let root = path.parent().context("运行副本缺少父目录")?;
    for (name, expected) in files {
        let file = path.join(name);
        let meta = ensure_managed_non_symlink_path(root, &file)?;
        anyhow::ensure!(
            meta.is_file() && FileFingerprint::from_metadata(&meta) == *expected,
            "运行文件已变化：{name}"
        );
        #[cfg(windows)]
        crate::fs_util::remove_file_clearing_readonly(&file, &meta, false)?;
        #[cfg(not(windows))]
        fs::remove_file(file)?;
    }
    fs::remove_dir(path)?;
    Ok(())
}

#[cfg(any(windows, test))]
pub(super) fn remove_runtime_trash(path: &Path) -> Result<()> {
    let files = verified_prune_files(path)?;
    remove_prune_files(path, &files)
}

#[cfg(any(windows, test))]
pub(super) fn remove_runtime_copy_safely(path: &Path) -> Result<()> {
    let files = verified_prune_files(path)?;
    anyhow::ensure!(
        files.len() == WINDOWS_CLI_RUNTIME_FILES.len() + 1,
        "运行副本已变化"
    );
    let quarantine =
        path.with_file_name(format!(".trash-{}", crate::uuid::Uuid::new_v4().simple()));
    fs::rename(path, &quarantine)?;
    remove_prune_files(&quarantine, &files)
}
