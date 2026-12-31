use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const MAX_FILE: u64 = 4 * 1024 * 1024;
pub const MAX_TOTAL: u64 = 32 * 1024 * 1024;
pub const MAX_FILES: usize = 2048;

pub const MAX_INVENTORY_BYTES: u64 = 64 * 1024 * 1024;

/// 仅在一次清单读取中复用文件内容；后续事务重新建立缓存。
#[derive(Default)]
pub struct ReadCache {
    files: BTreeMap<PathBuf, Option<Vec<u8>>>,
    bytes_read: u64,
    budget_exceeded: bool,
}
impl ReadCache {
    pub fn read(&mut self, path: &Path) -> Result<Option<&[u8]>> {
        self.ensure_complete()?;
        if !self.files.contains_key(path) {
            let remaining = MAX_INVENTORY_BYTES.saturating_sub(self.bytes_read);
            let bytes = read_limited(path, MAX_FILE.min(remaining))?;
            let size = bytes.as_ref().map_or(0, |bytes| bytes.len() as u64);
            if size > MAX_FILE {
                anyhow::bail!("文件超过大小限制");
            }
            if size > remaining {
                self.budget_exceeded = true;
                self.ensure_complete()?;
            }
            self.bytes_read += size;
            self.files.insert(path.to_path_buf(), bytes);
        }
        Ok(self.cached(path))
    }

    pub fn cached(&self, path: &Path) -> Option<&[u8]> {
        self.files.get(path).and_then(|value| value.as_deref())
    }

    // 部分条目允许降级展示，但预算耗尽不得被这类错误恢复掩盖。
    pub fn ensure_complete(&self) -> Result<()> {
        ensure!(
            !self.budget_exceeded,
            "扩展清单读取总量超过 64 MiB，未生成完整清单；请减少当前范围或缓存中的资源后重试"
        );
        Ok(())
    }
}

pub fn updated_at(path: &Path) -> Option<String> {
    fs::metadata(path)
        .ok()?
        .modified()
        .ok()
        .map(format_rfc3339_utc)
}

fn format_rfc3339_utc(time: SystemTime) -> String {
    let (secs, nanos) = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(e) => {
            let d = e.duration();
            let s = d.as_secs() as i64;
            if d.subsec_nanos() == 0 {
                (-s, 0)
            } else {
                (-s - 1, 1_000_000_000 - d.subsec_nanos())
            }
        }
    };
    let days = secs.div_euclid(86_400);
    let sec_of_day = secs.rem_euclid(86_400);
    let hour = sec_of_day / 3_600;
    let minute = (sec_of_day % 3_600) / 60;
    let second = sec_of_day % 60;
    // Howard Hinnant's civil_from_days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    if nanos == 0 {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}+00:00")
    } else {
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{nanos:09}+00:00")
    }
}

pub fn writable(path: &Path) -> bool {
    for parent in path.ancestors() {
        let meta = match fs::metadata(parent) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        };
        if parent != path && !meta.is_dir() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            let Ok(cpath) = CString::new(parent.as_os_str().as_bytes()) else {
                return false;
            };
            // 原子替换需要在父目录中创建临时文件并重命名。
            let access = if meta.is_dir() {
                libc::W_OK | libc::X_OK
            } else {
                libc::W_OK
            };
            if unsafe { libc::access(cpath.as_ptr(), access) } != 0 {
                return false;
            }
        }
        #[cfg(not(unix))]
        if !meta.is_dir() && meta.permissions().readonly() {
            return false;
        }
        if meta.is_dir() {
            return true;
        }
    }
    false
}

/// 纯标准库 FIPS 180-4 SHA-256（无 unsafe、零外部依赖）。
pub fn digest(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(bytes.len() + 72);
    padded.extend_from_slice(bytes);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
    }
    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{word:08x}");
    }
    hex
}

fn safe_path_metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    ensure!(path.is_absolute(), "必须使用绝对路径");
    ensure!(
        !path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir)),
        "路径不能包含相对跳转"
    );
    // 只拒绝目标自身的符号链接：它才是跳转到预期范围之外的载体，而祖先目录
    // 带链接是系统常态（macOS 的 /tmp、/var、/etc 都是链接）。逐级拒绝会让
    // CODEX_HOME 落在这些路径下时整个模块不可用，而它并不增加任何防护。
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            // Rust 标准库的 is_symlink 在 Windows 上按 Name Surrogate 判定，
            // 不会把 OneDrive 云占位文件或 WOF 压缩文件误判为符号链接。
            ensure!(
                !meta.file_type().is_symlink(),
                "拒绝符号链接目标: {}",
                path.display()
            );
            Ok(Some(meta))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn safe_path(path: &Path) -> Result<()> {
    safe_path_metadata(path)?;
    Ok(())
}

/// 校验 `path` 位于 `root` 内：允许 `root` 以上的系统级链接，但拒绝 `root` 及
/// 其之下每一级已存在路径分量中的符号链接或目录联接。
pub fn safe_path_under(root: &Path, path: &Path) -> Result<Option<fs::Metadata>> {
    ensure!(root.is_absolute() && path.is_absolute(), "必须使用绝对路径");
    ensure!(
        !root
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
            && !path
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir)),
        "路径不能包含相对跳转"
    );
    let rel = path.strip_prefix(root).context("目标超出受管理目录范围")?;
    let mut last = safe_path_metadata(root)?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        current.push(component);
        match safe_path_metadata(&current)? {
            Some(meta) => last = Some(meta),
            None => return Ok(None),
        }
    }
    Ok(last)
}

fn ensure_opened_file_matches_path(path: &Path, opened: &fs::File) -> Result<()> {
    let current = fs::symlink_metadata(path)
        .with_context(|| format!("读取期间目标消失或无法检查: {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = opened.metadata()?;
        ensure!(
            !current.file_type().is_symlink()
                && current.dev() == opened.dev()
                && current.ino() == opened.ino(),
            "目标在读取期间发生变化: {}",
            path.display()
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let file_identity = |file: &fs::File| -> Result<(u64, u64)> {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
                .map_err(|error| anyhow::anyhow!("读取 Windows 文件身份失败: {error}"))?;
            Ok((
                u64::from(info.dwVolumeSerialNumber),
                (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            ))
        };
        let current_file = fs::File::open(path)
            .with_context(|| format!("读取期间目标消失或无法检查: {}", path.display()))?;
        let current_after_open = fs::symlink_metadata(path)
            .with_context(|| format!("读取期间目标消失或无法检查: {}", path.display()))?;
        ensure!(
            !current.file_type().is_symlink()
                && !current_after_open.file_type().is_symlink()
                && file_identity(opened)? == file_identity(&current_file)?,
            "目标在读取期间发生变化: {}",
            path.display()
        );
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = opened;
        safe_path(path)?;
    }
    Ok(())
}

pub fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let bytes = read_limited(path, MAX_FILE)?;
    ensure!(
        bytes
            .as_ref()
            .is_none_or(|bytes| bytes.len() as u64 <= MAX_FILE),
        "文件超过大小限制"
    );
    Ok(bytes)
}

// 多读一个字节以检测文件增长及预算超限，避免依赖读取前的元数据。
fn read_limited(path: &Path, limit: u64) -> Result<Option<Vec<u8>>> {
    // Windows 打开目录时会先报拒绝访问，因此在打开前就检查目标类型。
    if let Some(meta) = safe_path_metadata(path)? {
        ensure!(meta.is_file(), "目标不是普通文件: {}", path.display());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut f = match options.open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("读取失败: {}", path.display())),
    };
    let meta = f.metadata()?;
    ensure!(meta.is_file(), "目标不是普通文件");
    ensure_opened_file_matches_path(path, &f)?;
    let capacity = usize::try_from(meta.len().min(limit.saturating_add(1))).unwrap_or(0);
    let mut bytes = Vec::with_capacity(capacity);
    (&mut f).take(limit + 1).read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

pub fn private_dir(path: &Path) -> Result<()> {
    safe_path(path)?;
    if !path.exists() {
        fs::create_dir_all(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
    }
    ensure!(path.is_dir(), "目标不是目录");
    Ok(())
}

pub fn file_mode(path: &Path) -> Result<Option<u32>> {
    safe_path(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(path) {
            Ok(meta) => Ok(Some(meta.permissions().mode() & 0o777)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

fn atomic_write_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    safe_path(path)?;
    let parent = path.parent().context("目标没有父目录")?;
    private_dir(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(mode.unwrap_or(0o600) & 0o777))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub fn apply(path: &Path, data: &Option<Vec<u8>>, mode: Option<u32>) -> Result<()> {
    if let Some(bytes) = data {
        ensure!(
            bytes.len() as u64 <= MAX_FILE,
            "文件超过大小限制，未执行写入"
        );
        atomic_write_mode(path, bytes, mode)
    } else {
        safe_path(path)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn writable_requires_parent_write_and_search_permissions() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("config");
        fs::create_dir(&dir).unwrap();
        let file = dir.join("config.toml");
        fs::write(&file, b"").unwrap();
        let missing = dir.join("new/entry");
        assert!(writable(&file) && writable(&missing));
        for mode in [0o555, 0o600] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
            assert!(!writable(&file));
            assert!(!writable(&dir));
            assert!(!writable(&missing));
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        assert!(!writable(&file));
    }

    #[test]
    fn opened_file_identity_rejects_a_replaced_path() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let file = fs::File::open(&first).unwrap();
        let error = ensure_opened_file_matches_path(&second, &file).unwrap_err();
        assert!(error.to_string().contains("目标在读取期间发生变化"));
    }
}

pub fn walk(root: &Path) -> Result<Vec<PathBuf>> {
    let Some(meta) = safe_path_metadata(root)? else {
        return Ok(vec![]);
    };
    ensure!(meta.is_dir(), "目标不是目录");
    let mut files = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut total = 0u64;
    let mut entries = 0usize;
    while let Some((dir, depth)) = pending.pop() {
        ensure!(depth <= 20, "目录层级超过限制");
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            entries += 1;
            ensure!(entries <= MAX_FILES, "目录条目超过限制");
            let path = entry.path();
            let Some(m) = safe_path_metadata(&path)? else {
                continue;
            };
            if m.is_dir() {
                pending.push((path, depth + 1));
            } else if m.is_file() {
                ensure!(m.len() <= MAX_FILE, "文件超过大小限制");
                total += m.len();
                ensure!(total <= MAX_TOTAL, "目录内容超过总大小限制");
                files.push(path);
            } else {
                bail!("目录包含特殊文件");
            }
        }
    }
    files.sort();
    Ok(files)
}
