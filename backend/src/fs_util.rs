use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::sha2::{Digest, Sha256};
use anyhow::Context;

pub(crate) fn timestamp_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub(crate) fn timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// 删除文件；文件本就不存在视为成功。
pub(crate) fn remove_file_if_exists(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) trait LockContentionError {
    fn is_contended(&self) -> bool;
}

impl LockContentionError for std::io::Error {
    fn is_contended(&self) -> bool {
        self.kind() == std::io::ErrorKind::WouldBlock
    }
}

impl LockContentionError for std::fs::TryLockError {
    fn is_contended(&self) -> bool {
        matches!(self, std::fs::TryLockError::WouldBlock)
    }
}

/// `try_lock` 失败是否表示锁被其他进程占用。
pub(crate) fn file_lock_is_contended(error: &impl LockContentionError) -> bool {
    error.is_contended()
}

/// 在超时范围内重试独占锁，最后一次等待不超过剩余时间。
pub(crate) fn acquire_exclusive_lock_with_timeout(
    file: &File,
    _lock_path: &Path,
    timeout: Duration,
    retry: Duration,
    timeout_msg: impl Fn() -> String,
    lock_err_msg: impl Fn() -> String,
) -> anyhow::Result<()> {
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => {
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    anyhow::bail!(timeout_msg());
                }
                std::thread::sleep(retry.min(timeout.saturating_sub(elapsed)));
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error).with_context(&lock_err_msg);
            }
        }
    }
}

/// 加锁后确认路径仍指向被锁的那个文件。空闲状态清理会删除锁文件；若删除发生在
/// 本进程打开之后、拿到锁之前，锁住的是已脱离目录的旧文件，其他进程会在新建的
/// 同名文件上同时持锁。返回 false 时调用方应丢弃句柄并重新打开。
pub(crate) fn locked_file_matches_path(file: &File, path: &Path) -> bool {
    let Ok(current) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.metadata()
            .is_ok_and(|locked| locked.dev() == current.dev() && locked.ino() == current.ino())
    }
    #[cfg(not(unix))]
    {
        // Windows 上已删除但仍被打开的文件处于删除挂起状态，按路径取元数据会失败，
        // 上面的检查已覆盖该情况。
        let _ = (file, current);
        true
    }
}

/// 以毫秒时间戳命名的唯一子目录（不创建）。同一毫秒内的重复调用追加 `-n` 后缀。
/// 此前 session_index_cleanup 与 codex_config 各自实现了一份备份目录命名。
pub(crate) fn unique_timestamp_dir(root: &Path) -> PathBuf {
    let base = timestamp_millis().to_string();
    let mut path = root.join(&base);
    let mut suffix = 0usize;
    while path.exists() {
        suffix += 1;
        path = root.join(format!("{base}-{suffix}"));
    }
    path
}

/// 保留 `keep` 个最新的受管目录，删除其余。`sort_key` 返回 `None` 的条目不受管，
/// 不参与计数也不会被删除；`Some(key)` 越大表示越新。删除失败静默忽略。
pub(crate) fn prune_dirs(root: &Path, keep: usize, sort_key: impl Fn(&Path) -> Option<u128>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut managed = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let path = entry.path();
            let key = sort_key(&path)?;
            Some((key, path))
        })
        .collect::<Vec<_>>();
    if managed.len() <= keep {
        return;
    }
    managed.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
    for (_, path) in managed.drain(keep..) {
        let _ = fs::remove_dir_all(&path);
    }
}

/// 小写十六进制 SHA-256。此前 subagent_gate、subagent_orchestrator、
/// session_index_cleanup 各有一份逐字节相同的实现。
pub(crate) fn sha256_hex_str(value: &str) -> String {
    sha256_hex(value.as_bytes())
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// 与目标同目录的一次性临时文件名。随机 UUID 保证同一进程、同一毫秒内的
/// 并发写者也不会覆盖对方的临时文件。
pub(crate) fn unique_temp_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "codey".to_string());
    parent.join(format!(
        ".{file_name}.codey-{}.tmp",
        crate::uuid::Uuid::new_v4()
    ))
}

/// 把写好的同目录临时文件替换到目标位置。Windows 文件占用导致替换失败时，
/// 必须保留原目标；不能先删除目标再重试，否则重试失败会让两份文件同时丢失。
/// 失败路径只清理本次写入的临时文件。
pub(crate) fn persist_temp_file(temp: &Path, destination: &Path) -> std::io::Result<()> {
    match fs::rename(temp, destination) {
        Ok(()) => {
            if let Some(parent) = destination.parent() {
                // Directory syncing is unsupported on some filesystems. The
                // file itself is already durable; this best-effort sync closes
                // the rename durability gap where the platform supports it.
                let _ = File::open(parent).and_then(|directory| directory.sync_all());
            }
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(temp);
            Err(error)
        }
    }
}

fn atomic_write_with(
    destination: &Path,
    write_temp: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let temp = unique_temp_path(destination);
    if let Err(error) = write_temp(&temp) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    persist_temp_file(&temp, destination)
}

pub(crate) fn atomic_write(destination: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    atomic_write_with(destination, |temp| {
        let mut file = OpenOptions::new().write(true).create_new(true).open(temp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })?;
    Ok(())
}

pub(crate) fn atomic_write_private(destination: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    atomic_write_with(destination, |temp| {
        #[cfg(unix)]
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(temp)?;
            file.write_all(bytes)?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            let mut file = OpenOptions::new().write(true).create_new(true).open(temp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        Ok(())
    })?;
    Ok(())
}

pub(crate) fn atomic_write_private_with_parent(
    destination: &Path,
    bytes: &[u8],
) -> anyhow::Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| anyhow::anyhow!("path has no parent: {}", destination.display()))?;
    fs::create_dir_all(parent)?;
    atomic_write_private(destination, bytes)
}

pub(crate) fn atomic_write_preserving_permissions(
    destination: &Path,
    bytes: &[u8],
) -> anyhow::Result<()> {
    atomic_write_with(destination, |temp| {
        let mut file = OpenOptions::new().write(true).create_new(true).open(temp)?;
        file.write_all(bytes)?;
        if let Ok(metadata) = fs::metadata(destination) {
            fs::set_permissions(temp, metadata.permissions())?;
        }
        file.sync_all()
    })?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileFingerprint {
    pub len: u64,
    pub modified_ns: Option<u128>,
    #[cfg(unix)]
    pub dev: u64,
    #[cfg(unix)]
    pub ino: u64,
    #[cfg(windows)]
    pub creation_time: u64,
    #[cfg(windows)]
    pub file_attributes: u32,
}

impl FileFingerprint {
    pub(crate) fn from_metadata(metadata: &fs::Metadata) -> Self {
        let modified_ns = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos());
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        Self {
            len: metadata.len(),
            modified_ns,
            #[cfg(unix)]
            dev: metadata.dev(),
            #[cfg(unix)]
            ino: metadata.ino(),
            #[cfg(windows)]
            creation_time: metadata.creation_time(),
            #[cfg(windows)]
            file_attributes: metadata.file_attributes(),
        }
    }

    /// 只比较文件身份（设备与 inode / 创建时间），忽略大小与修改时间，用于持续写入的数据库文件。
    pub(crate) fn same_identity(&self, other: &Self) -> bool {
        #[cfg(unix)]
        {
            self.dev == other.dev && self.ino == other.ino
        }
        #[cfg(windows)]
        {
            self.creation_time == other.creation_time
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = other;
            true
        }
    }
}

/// 检查元数据是否为符号链接或路径重定向类重解析点（含 Windows 目录 Junction 与卷挂载点）。
/// Rust 标准库在 Windows 上仅将 Name Surrogate 重解析点（`reparse_tag & 0x2000_0000 != 0`，
/// 覆盖符号链接、目录 Junction、卷挂载点与 WSL 链接）判为 `is_symlink()`，不会误伤
/// OneDrive 云同步、WOF 透明压缩或数据去重等非链接重解析属性。
pub(crate) fn is_symlink_or_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// 检查元数据是否为 Windows 目录符号链接或目录 Junction（不能由 `fs::remove_file` 移除）。
pub(crate) fn is_directory_symlink(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        metadata.file_type().is_symlink_dir()
    }
    #[cfg(not(windows))]
    {
        let _ = metadata;
        false
    }
}

#[cfg(windows)]
pub(crate) fn remove_file_clearing_readonly(
    path: &Path,
    meta: &fs::Metadata,
    is_link: bool,
) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(error)
            if error.kind() == std::io::ErrorKind::PermissionDenied
                && !is_link
                && meta.permissions().readonly() =>
        {
            let original = meta.permissions();
            let mut writable = original.clone();
            #[expect(
                clippy::permissions_set_readonly_false,
                reason = "仅在 Windows 清除只读属性，不改变访问控制列表"
            )]
            writable.set_readonly(false);
            if fs::set_permissions(path, writable).is_err() {
                return Err(error);
            }
            match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(retry_error) => {
                    let _ = fs::set_permissions(path, original);
                    Err(retry_error)
                }
            }
        }
        other => other,
    }
}

#[cfg(any(windows, test))]
pub(crate) fn normalize_windows_path_key(raw: &str) -> String {
    let replaced = raw.replace('/', r"\");
    let lower = replaced.to_lowercase();
    let stripped = if let Some(rest) = lower.strip_prefix(r"\\?\unc\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = lower.strip_prefix(r"\\?\") {
        rest.to_string()
    } else if let Some(rest) = lower.strip_prefix(r"\\.\") {
        rest.to_string()
    } else {
        lower
    };
    let mut normalized = String::with_capacity(stripped.len());
    let is_unc = stripped.starts_with(r"\\");
    let body = if is_unc {
        normalized.push_str(r"\\");
        &stripped[2..]
    } else {
        stripped.as_str()
    };
    let mut prev_sep = false;
    for ch in body.chars() {
        if ch == '\\' {
            if !prev_sep {
                normalized.push('\\');
                prev_sep = true;
            }
        } else {
            normalized.push(ch);
            prev_sep = false;
        }
    }
    // 去掉非根目录（例如 `c:\`）末尾的分隔符，保证不同写法生成一致键。
    while normalized.len() > 1 && normalized.ends_with('\\') {
        let bytes = normalized.as_bytes();
        if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            break;
        }
        normalized.pop();
    }
    normalized
}

pub(crate) fn windows_path_comparison_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        normalize_windows_path_key(&resolved.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        resolved.to_string_lossy().into_owned()
    }
}

/// 判断两个受管目录路径是否指向同一目录（优先词法比较，必要时按规范路径比较）。
pub(crate) fn same_managed_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca == cb;
    }
    #[cfg(windows)]
    {
        normalize_windows_path_key(&a.to_string_lossy())
            == normalize_windows_path_key(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    false
}

/// 判断两个受管目录是否存在相等或父子包含关系（同时覆盖链接/Junction 指向同一目标的情况）。
pub(crate) fn managed_paths_overlap(a: &Path, b: &Path) -> bool {
    if a.starts_with(b) || b.starts_with(a) {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b)) {
        return ca.starts_with(&cb) || cb.starts_with(&ca);
    }
    #[cfg(windows)]
    {
        let ka = normalize_windows_path_key(&a.to_string_lossy());
        let kb = normalize_windows_path_key(&b.to_string_lossy());
        let is_prefix = |parent: &str, child: &str| {
            child == parent
                || (child.starts_with(parent)
                    && (parent.ends_with('\\')
                        || child.as_bytes().get(parent.len()) == Some(&b'\\')))
        };
        is_prefix(&ka, &kb) || is_prefix(&kb, &ka)
    }
    #[cfg(not(windows))]
    false
}

/// 逐级校验 `target` 位于受管理根目录 `root` 内：允许 `root` 本身是用户重定向到有效目录的链接或
/// Junction，但从 `root` 往下的每一级子路径组件均不得为符号链接或路径重定向类重解析点。
pub(crate) fn ensure_managed_non_symlink_path(
    root: &Path,
    target: &Path,
) -> std::io::Result<fs::Metadata> {
    use std::path::Component;

    let rel = target.strip_prefix(root).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("路径超出受管理根目录：{}", target.display()),
        )
    })?;
    let root_meta = fs::metadata(root)?;
    if !root_meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("受管理根目录不是有效目录：{}", root.display()),
        ));
    }
    let mut current = root.to_path_buf();
    let mut last_meta = root_meta;
    for component in rel.components() {
        match component {
            Component::CurDir => continue,
            Component::Normal(part) => {
                current.push(part);
                let meta = fs::symlink_metadata(&current)?;
                if is_symlink_or_reparse_point(&meta) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        format!("拒绝跟随受管理目录内的链接：{}", current.display()),
                    ));
                }
                last_meta = meta;
            }
            _ => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("路径包含不允许的相对跳转组件：{}", target.display()),
                ));
            }
        }
    }
    Ok(last_meta)
}

pub(crate) fn read_bounded(path: &Path, max_bytes: u64) -> anyhow::Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "不是可信普通文件：{}",
        path.display()
    );
    anyhow::ensure!(
        metadata.len() <= max_bytes,
        "文件超过 {} 字节上限：{}",
        max_bytes,
        path.display()
    );
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= max_bytes,
        "文件读取期间超过 {} 字节上限：{}",
        max_bytes,
        path.display()
    );
    Ok(bytes)
}

#[cfg(all(test, feature = "unit-tests"))]
mod tests {
    use super::*;

    #[test]
    fn locked_file_must_still_be_the_file_at_its_path() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("hook-state.lock");
        let opened = File::create(&path).unwrap();
        assert!(locked_file_matches_path(&opened, &path));
        // A sweep removed the lock after it was opened: the handle is orphaned.
        fs::remove_file(&path).unwrap();
        assert!(!locked_file_matches_path(&opened, &path));
        // Another process recreated the name; it is still not our file.
        let recreated = File::create(&path).unwrap();
        #[cfg(unix)]
        assert!(!locked_file_matches_path(&opened, &path));
        assert!(locked_file_matches_path(&recreated, &path));
    }

    #[test]
    fn exclusive_lock_times_out_then_succeeds_after_release() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.lock");
        let first = File::create(&path).unwrap();
        let second = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        first.try_lock().unwrap();

        let acquire = || {
            acquire_exclusive_lock_with_timeout(
                &second,
                &path,
                Duration::from_millis(5),
                Duration::from_millis(1),
                || "lock timeout".to_string(),
                || "lock failed".to_string(),
            )
        };
        assert_eq!(acquire().unwrap_err().to_string(), "lock timeout");
        first.unlock().unwrap();
        acquire().unwrap();
        second.unlock().unwrap();
    }

    #[test]
    fn temp_paths_are_unique_for_the_same_destination() {
        let destination = Path::new("state/config.toml");
        let first = unique_temp_path(destination);
        let second = unique_temp_path(destination);

        assert_ne!(first, second);
        assert_eq!(first.parent(), destination.parent());
        assert_eq!(second.parent(), destination.parent());
    }

    #[test]
    fn persisted_temp_file_replaces_destination_and_removes_temp() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("state.json");
        let temp = unique_temp_path(&destination);
        fs::write(&destination, b"old").unwrap();
        fs::write(&temp, b"new").unwrap();

        persist_temp_file(&temp, &destination).unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"new");
        assert!(!temp.exists());
    }

    #[test]
    fn failed_persist_removes_the_temporary_file() {
        let directory = tempfile::tempdir().unwrap();
        let temp = directory.path().join("state.tmp");
        let destination = directory.path().join("missing").join("state.json");
        fs::write(&temp, b"temporary").unwrap();

        let error = persist_temp_file(&temp, &destination).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert!(!temp.exists());
        assert!(!destination.exists());
    }

    #[test]
    fn failed_persist_preserves_existing_destination_when_temp_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("session_index.jsonl");
        let temp = unique_temp_path(&destination);
        fs::write(&destination, b"history-one\nhistory-two\n").unwrap();

        assert!(persist_temp_file(&temp, &destination).is_err());

        assert_eq!(
            fs::read(&destination).unwrap(),
            b"history-one\nhistory-two\n"
        );
    }

    #[cfg(windows)]
    #[test]
    fn locked_temp_never_removes_existing_destination() {
        use std::os::windows::fs::OpenOptionsExt;

        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("session_index.jsonl");
        let temp = unique_temp_path(&destination);
        fs::write(&destination, b"original history").unwrap();
        fs::write(&temp, b"updated history").unwrap();
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&temp)
            .unwrap();

        assert!(persist_temp_file(&temp, &destination).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"original history");
        drop(locked);
    }

    #[test]
    fn atomic_write_replaces_destination() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("state.json");
        fs::write(&destination, b"old").unwrap();

        atomic_write(&destination, b"new").unwrap();

        assert_eq!(fs::read(destination).unwrap(), b"new");
    }

    #[test]
    fn bounded_read_rejects_oversized_state() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.json");
        fs::write(&path, b"12345").unwrap();

        assert_eq!(read_bounded(&path, 5).unwrap(), b"12345");
        assert!(read_bounded(&path, 4).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn private_atomic_write_uses_private_permissions() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("secret.json");

        atomic_write_private(&destination, b"secret").unwrap();

        let mode = fs::metadata(destination).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_can_preserve_existing_permissions() {
        let directory = tempfile::tempdir().unwrap();
        let destination = directory.path().join("state.json");
        fs::write(&destination, b"old").unwrap();
        fs::set_permissions(&destination, fs::Permissions::from_mode(0o640)).unwrap();

        atomic_write_preserving_permissions(&destination, b"new").unwrap();

        let mode = fs::metadata(destination).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640);
    }

    #[cfg(any(unix, windows))]
    fn create_test_dir_link(target: &Path, link: &Path) {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).unwrap();
        }
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .status()
                .expect("spawn mklink /J");
            assert!(status.success(), "mklink /J failed: {status}");
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn managed_path_allows_linked_root_but_rejects_inner_links_and_invalid_roots() {
        let directory = tempfile::tempdir().unwrap();
        let real_root = directory.path().join("real-root");
        let outside_dir = directory.path().join("outside");
        fs::create_dir_all(real_root.join("sub")).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(real_root.join("sub/data.sqlite"), b"ok").unwrap();
        fs::write(outside_dir.join("secret.txt"), b"keep").unwrap();

        let linked_root = directory.path().join("linked-root");
        create_test_dir_link(&real_root, &linked_root);

        // 根目录本身为符号链接或 Windows Junction 时允许访问根目录及其下普通文件
        assert!(
            ensure_managed_non_symlink_path(&linked_root, &linked_root)
                .unwrap()
                .is_dir()
        );
        assert!(
            ensure_managed_non_symlink_path(&linked_root, &linked_root.join("sub/data.sqlite"))
                .unwrap()
                .is_file()
        );
        assert!(same_managed_dir(&linked_root, &real_root));
        assert!(managed_paths_overlap(&linked_root, &real_root));

        // 目录内部的目录链接/Junction 必须继续被拒绝
        let inner_dir_link = real_root.join("escape-dir");
        create_test_dir_link(&outside_dir, &inner_dir_link);
        let err = ensure_managed_non_symlink_path(
            &linked_root,
            &linked_root.join("escape-dir/secret.txt"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("拒绝跟随受管理目录内的链接"));

        // 悬空根目录链接返回 NotFound
        let broken_target = directory.path().join("vanished");
        fs::create_dir_all(&broken_target).unwrap();
        let broken_root = directory.path().join("broken-root");
        create_test_dir_link(&broken_target, &broken_root);
        fs::remove_dir(&broken_target).unwrap();
        let err = ensure_managed_non_symlink_path(&broken_root, &broken_root).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        // 指向普通文件的根目录链接或内部文件链接必须拒绝（Unix 无需管理员权限）
        #[cfg(unix)]
        {
            let plain_file = directory.path().join("not-a-dir.txt");
            fs::write(&plain_file, b"file").unwrap();
            let file_root = directory.path().join("file-root");
            std::os::unix::fs::symlink(&plain_file, &file_root).unwrap();
            let err = ensure_managed_non_symlink_path(&file_root, &file_root).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
            assert!(err.to_string().contains("受管理根目录不是有效目录"));

            let inner_file_link = real_root.join("sub/escape.txt");
            std::os::unix::fs::symlink(outside_dir.join("secret.txt"), &inner_file_link).unwrap();
            let err =
                ensure_managed_non_symlink_path(&linked_root, &linked_root.join("sub/escape.txt"))
                    .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn windows_path_comparison_key_normalizes_prefixes_slashes_and_case() {
        assert_eq!(
            normalize_windows_path_key(r"\\?\C:\Users\Dev\AppData\Local\Codey/codex-runtime/"),
            r"c:\users\dev\appdata\local\codey\codex-runtime"
        );
        assert_eq!(
            normalize_windows_path_key(r"\\?\UNC\Server\Share\Codey\"),
            r"\\server\share\codey"
        );
        assert_eq!(normalize_windows_path_key(r"\\?\C:\"), r"c:\");
        assert_eq!(
            normalize_windows_path_key(r"//?/unc/Server//Share\Üser\"),
            r"\\server\share\üser"
        );
    }
}
