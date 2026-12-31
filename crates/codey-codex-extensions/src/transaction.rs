use crate::fsutil;
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

fn generate_audit_uuid_v4() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut b = [0u8; 16];
    let filled = {
        #[cfg(unix)]
        {
            use std::io::Read;
            fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut b))
                .is_ok()
        }
        #[cfg(windows)]
        {
            #[link(name = "advapi32")]
            unsafe extern "system" {
                fn SystemFunction036(buf: *mut u8, len: u32) -> u8;
            }
            unsafe { SystemFunction036(b.as_mut_ptr(), b.len() as u32) != 0 }
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    };
    if !filled {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        b[..8].copy_from_slice(&(nanos as u64).to_le_bytes());
        b[8..].copy_from_slice(&(seq ^ (u64::from(std::process::id()) << 32)).to_le_bytes());
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}

pub struct Change {
    pub path: PathBuf,
    pub before: Option<Vec<u8>>,
    pub after: Option<Vec<u8>>,
    pub before_mode: Option<u32>,
    pub after_mode: Option<u32>,
    pub removal_root: Option<PathBuf>,
}

impl Change {
    pub fn new(path: PathBuf, after: Option<Vec<u8>>) -> Result<Self> {
        ensure!(
            after
                .as_ref()
                .is_none_or(|b| b.len() as u64 <= fsutil::MAX_FILE),
            "文件超过大小限制，未执行写入"
        );
        let before_mode = fsutil::file_mode(&path)?;
        Ok(Self {
            before: fsutil::read(&path)?,
            before_mode,
            after_mode: after.as_ref().and(before_mode.map(|m| 0o600 | (m & 0o100))),
            path,
            after,
            removal_root: None,
        })
    }

    /// 托管文件的摘要校验和事务快照使用同一次读取。只允许末级目标是链接。
    pub fn remove_managed(
        path: PathBuf,
        root: &Path,
        digest: &str,
        expected_mode: Option<u32>,
    ) -> Result<Self> {
        let parent = path.parent().context("待删除目标缺少父目录")?;
        fsutil::safe_path_under(root, parent)?;
        let content = fsutil::read(&path);
        if let Ok(bytes) = &content {
            ensure!(
                bytes
                    .as_deref()
                    .is_some_and(|bytes| fsutil::digest(bytes) == digest),
                "Skill 文件已被外部修改，拒绝覆盖或删除"
            );
        }
        let mode = fsutil::file_mode(&path);
        if let (Some(expected), Ok(actual)) = (expected_mode, &mode) {
            ensure!(
                *actual == Some(expected),
                "Skill 文件权限已被外部修改，拒绝覆盖或删除"
            );
        }
        // 登记项变为链接或不可读文件时只移除该路径，无法为它保留恢复副本。
        let (before, before_mode) = match (content, mode) {
            (Ok(bytes), Ok(mode)) => (bytes, mode),
            _ => (None, None),
        };
        Ok(Self {
            path,
            before,
            after: None,
            before_mode,
            after_mode: None,
            removal_root: Some(root.to_path_buf()),
        })
    }

    fn check_removal_parent(&self) -> Result<()> {
        if let Some(root) = &self.removal_root {
            let parent = self.path.parent().context("待删除目标缺少父目录")?;
            fsutil::safe_path_under(root, parent)?;
        }
        Ok(())
    }

    fn unverified_removal(&self) -> bool {
        self.removal_root.is_some() && self.before.is_none()
    }

    pub fn matches_before(&self) -> Result<bool> {
        self.check_removal_parent()?;
        if self.unverified_removal() {
            return match fs::symlink_metadata(&self.path) {
                Ok(_) => Ok(true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e.into()),
            };
        }
        self.matches(&self.before, self.before_mode)
    }

    pub fn matches_after(&self) -> Result<bool> {
        self.check_removal_parent()?;
        if self.unverified_removal() {
            return match fs::symlink_metadata(&self.path) {
                Ok(_) => Ok(false),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
                Err(e) => Err(e.into()),
            };
        }
        self.matches(&self.after, self.after_mode)
    }

    fn matches(&self, bytes: &Option<Vec<u8>>, mode: Option<u32>) -> Result<bool> {
        Ok(fsutil::read(&self.path)? == *bytes
            && (bytes.is_none() || mode.is_none() || fsutil::file_mode(&self.path)? == mode))
    }
}

pub struct Locks {
    _files: Vec<fs::File>,
}

fn lock_key(path: &Path) -> String {
    let mut existing = path;
    let mut tail = Vec::new();
    let canonical = loop {
        match fs::canonicalize(existing) {
            Ok(base) => {
                let mut full = base;
                for part in tail.iter().rev() {
                    full.push(part);
                }
                break full;
            }
            Err(_) => {
                let Some(parent) = existing.parent() else {
                    break path.to_path_buf();
                };
                if let Some(name) = existing.file_name() {
                    tail.push(name);
                }
                existing = parent;
            }
        }
    };
    let raw = canonical.to_string_lossy();
    #[cfg(any(windows, target_os = "macos"))]
    let normalized = raw.to_lowercase();
    #[cfg(not(any(windows, target_os = "macos")))]
    let normalized = raw.into_owned();
    fsutil::digest(normalized.as_bytes())
}

pub fn lock(
    data_dir: &Path,
    codex_home: Option<&Path>,
    private_paths: &[PathBuf],
) -> Result<Locks> {
    let lock_dir = data_dir.join("locks");
    fsutil::private_dir(&lock_dir)?;
    let mut paths = private_paths
        .iter()
        .map(|path| lock_dir.join(format!("{}.lock", lock_key(path))))
        .collect::<Vec<_>>();
    paths.sort();
    paths.dedup();
    // 先按固定顺序取得私有锁，再与运行时共用配置文件旁的独占锁。
    if let Some(home) = codex_home {
        fsutil::private_dir(home)?;
        paths.push(home.join("config.toml.lock"));
    }
    let mut files = Vec::with_capacity(paths.len());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for path in paths {
        fsutil::safe_path_under(path.parent().context("配置锁缺少父目录")?, &path)?;
        let mut options = fs::OpenOptions::new();
        options.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    anyhow::bail!("等待配置锁超时，请稍后重试");
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        files.push(file);
    }
    Ok(Locks { _files: files })
}

fn audit(data: &Path, id: &str, operation: &str, target_count: usize, state: &str) -> Result<()> {
    let path = data.join("audit.jsonl");
    fsutil::safe_path(&path)?;
    let mut opts = fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    let record = serde_json::json!({"id":id,"operation":operation,"state":state,"at":SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),"targetCount":target_count});
    serde_json::to_writer(&mut f, &record)?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    Ok(())
}

pub fn commit(data: &Path, operation: &str, changes: Vec<Change>) -> Result<()> {
    commit_with_apply(data, operation, changes, fsutil::apply)
}

// 只在当前调用中保留原始内容；逐文件原子替换不保证进程中断时整批恢复。
enum CompensationOutcome {
    Restored,
    AlreadyRestored,
    RemovedWithoutBackup,
    ExternalChange,
    VerificationFailed,
}

fn compensate_change(
    change: &Change,
    apply: &mut impl FnMut(&Path, &Option<Vec<u8>>, Option<u32>) -> Result<()>,
) -> Result<CompensationOutcome> {
    if change.unverified_removal() {
        return Ok(CompensationOutcome::RemovedWithoutBackup);
    }
    if change
        .matches_after()
        .with_context(|| format!("检查 {} 当前内容失败", change.path.display()))?
    {
        change.check_removal_parent()?;
        apply(&change.path, &change.before, change.before_mode)
            .with_context(|| format!("恢复 {} 失败", change.path.display()))?;
        return Ok(
            if change
                .matches_before()
                .with_context(|| format!("校验 {} 恢复结果失败", change.path.display()))?
            {
                CompensationOutcome::Restored
            } else {
                CompensationOutcome::VerificationFailed
            },
        );
    }
    Ok(
        if change
            .matches_before()
            .with_context(|| format!("检查 {} 当前状态失败", change.path.display()))?
        {
            CompensationOutcome::AlreadyRestored
        } else {
            CompensationOutcome::ExternalChange
        },
    )
}

fn remove_unverified(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        // Windows 用 RemoveDirectory 删除目录符号链接和联接点，保留其目标。
        if fs::symlink_metadata(path)?.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

fn commit_with_apply(
    data: &Path,
    operation: &str,
    changes: Vec<Change>,
    mut apply: impl FnMut(&Path, &Option<Vec<u8>>, Option<u32>) -> Result<()>,
) -> Result<()> {
    ensure!(!changes.is_empty(), "没有可提交的修改");
    for change in &changes {
        ensure!(
            [&change.before, &change.after].iter().all(|b| b
                .as_ref()
                .is_none_or(|b| b.len() as u64 <= fsutil::MAX_FILE)),
            "文件超过大小限制，未执行写入"
        );
    }
    let total: usize = changes
        .iter()
        .map(|c| c.before.as_ref().map_or(0, Vec::len) + c.after.as_ref().map_or(0, Vec::len))
        .sum();
    ensure!(
        total as u64 <= fsutil::MAX_TOTAL * 2,
        "操作内容超过总大小限制"
    );
    for c in &changes {
        ensure!(c.matches_before()?, "文件已被其他程序修改，操作未提交");
    }
    let id = generate_audit_uuid_v4();
    audit(data, &id, operation, changes.len(), "prepared")?;
    let mut applied = 0;
    let result = (|| -> Result<()> {
        for c in &changes {
            ensure!(c.matches_before()?, "提交期间文件被其他程序修改");
            c.check_removal_parent()?;
            if c.unverified_removal() {
                remove_unverified(&c.path)
                    .with_context(|| format!("删除 {} 失败", c.path.display()))?;
                applied += 1;
            } else {
                // 原子替换可能在写入后同步目录失败，仍需检查本项能否恢复。
                applied += 1;
                apply(&c.path, &c.after, c.after_mode)?;
            }
        }
        for c in &changes {
            ensure!(c.matches_after()?, "提交后文件校验失败");
        }
        audit(data, &id, operation, changes.len(), "committed")?;
        Ok(())
    })();
    if let Err(error) = result {
        let mut recovered = true;
        let mut recovery_errors = Vec::new();
        for change in changes[..applied].iter().rev() {
            match compensate_change(change, &mut apply) {
                Ok(CompensationOutcome::Restored | CompensationOutcome::AlreadyRestored) => {}
                Ok(CompensationOutcome::RemovedWithoutBackup) => {
                    recovered = false;
                    recovery_errors.push(format!(
                        "{} 已删除，原内容无法读取，无法自动恢复",
                        change.path.display()
                    ));
                }
                Ok(CompensationOutcome::ExternalChange) => {
                    recovered = false;
                    recovery_errors.push(format!(
                        "检测到 {} 已被外部修改，未覆盖该文件",
                        change.path.display()
                    ));
                }
                Ok(CompensationOutcome::VerificationFailed) => {
                    recovered = false;
                    recovery_errors.push(format!(
                        "恢复 {} 后校验不一致，文件可能在恢复期间被修改",
                        change.path.display()
                    ));
                }
                Err(recovery_error) => {
                    recovered = false;
                    recovery_errors.push(format!(
                        "补偿 {} 失败：{recovery_error:#}",
                        change.path.display()
                    ));
                }
            }
        }
        let state = if recovered {
            "compensated"
        } else {
            "recovery-required"
        };
        let audit_error = audit(data, &id, operation, changes.len(), state).err();
        let mut context = if recovered {
            "操作失败，本次已写入的文件已恢复".to_string()
        } else {
            "操作失败，部分文件无法恢复，请检查当前配置".to_string()
        };
        if !recovery_errors.is_empty() {
            context.push_str("；恢复检查详情：");
            context.push_str(&recovery_errors.join("；"));
        }
        if let Some(audit_error) = audit_error {
            context.push_str("；写入恢复审计记录失败：");
            context.push_str(&format!("{audit_error:#}"));
        }
        return Err(error.context(context));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_lock_excludes_runtime_writers_and_keeps_private_locks_in_data_dir() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("codex");
        let data = root.join("data");
        let project_lock = root.join("project/.codex/config.toml.lock");
        let private_lock = data.join("extensions.lock");
        let locks = lock(
            &data,
            Some(&home),
            &[
                project_lock.clone(),
                private_lock.clone(),
                project_lock.clone(),
            ],
        )
        .unwrap();
        assert_eq!(fs::read_dir(data.join("locks")).unwrap().count(), 2);
        assert!(!private_lock.exists() && !project_lock.exists());
        let runtime = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(home.join("config.toml.lock"))
            .unwrap();
        assert!(matches!(
            runtime.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        drop(locks);
        runtime.try_lock().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn managed_removal_rechecks_the_parent_chain_during_commit() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let skill = root.join("skill");
        let dir = skill.join("scripts");
        let outside = root.join("outside");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("helper");
        fs::write(&path, b"original").unwrap();
        let first = root.join("first");
        let changes = vec![
            Change::new(first.clone(), Some(b"first".to_vec())).unwrap(),
            Change::remove_managed(path, &skill, &fsutil::digest(b"original"), None).unwrap(),
        ];
        let error = commit_with_apply(&root, "test", changes, |path, data, mode| {
            fsutil::apply(path, data, mode)?;
            if data.is_some() {
                fs::rename(&dir, &outside)?;
                std::os::unix::fs::symlink(&outside, &dir)?;
            }
            Ok(())
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("符号链接"));
        assert_eq!(fs::read(outside.join("helper")).unwrap(), b"original");
        assert!(!first.exists());
    }

    #[cfg(windows)]
    #[test]
    fn removing_a_registered_junction_preserves_its_target() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join("outside")).unwrap();
        fs::write(root.join("outside/helper"), b"keep").unwrap();
        let result = std::process::Command::new("cmd.exe")
            .current_dir(root)
            .args(["/D", "/C", "mklink", "/J", "link", "outside"])
            .status()
            .unwrap();
        assert!(result.success());
        let link = root.join("link");
        let removal = Change::remove_managed(link.clone(), root, "", None).unwrap();
        commit(root, "test", vec![removal]).unwrap();
        assert!(fs::symlink_metadata(link).is_err());
        assert_eq!(fs::read(root.join("outside/helper")).unwrap(), b"keep");
    }

    #[test]
    fn failed_unverified_removal_does_not_report_an_external_edit() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let directory = root.join("ordinary-directory");
        fs::create_dir(&directory).unwrap();
        let removal = Change::remove_managed(directory.clone(), &root, "", None).unwrap();
        let error = commit(&root, "test", vec![removal]).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("删除") && message.contains("ordinary-directory"),
            "{message}"
        );
        assert!(
            !message.contains("外部修改") && !message.contains("无法恢复"),
            "{message}"
        );
        assert!(directory.is_dir());
        assert!(
            fs::read_to_string(root.join("audit.jsonl"))
                .unwrap()
                .contains("compensated")
        );
    }

    #[test]
    fn failure_compensates_in_reverse_order_and_preserves_modes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let paths: Vec<_> = (0..3).map(|n| root.join(format!("file-{n}"))).collect();
        for path in &paths {
            fs::write(path, b"original").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
            }
        }
        let changes = paths
            .iter()
            .map(|path| Change::new(path.clone(), Some(b"changed".to_vec())).unwrap())
            .collect();
        let mut calls = Vec::new();
        let error = commit_with_apply(&root, "test", changes, |path, bytes, mode| {
            calls.push(path.to_path_buf());
            if calls.len() == 3 {
                anyhow::bail!("injected write failure");
            }
            fsutil::apply(path, bytes, mode)
        })
        .unwrap_err();
        assert!(error.to_string().contains("已恢复"));
        assert_eq!(
            calls,
            vec![
                paths[0].clone(),
                paths[1].clone(),
                paths[2].clone(),
                paths[1].clone(),
                paths[0].clone()
            ]
        );
        for path in &paths {
            assert_eq!(fs::read(path).unwrap(), b"original");
            #[cfg(unix)]
            assert_eq!(fsutil::file_mode(path).unwrap(), Some(0o640));
        }
        assert!(!root.join("snapshots").exists());
        let audit = fs::read_to_string(root.join("audit.jsonl")).unwrap();
        assert!(audit.contains("compensated"));
        assert!(!audit.contains("original") && !audit.contains("changed"));
    }

    #[test]
    fn compensation_refuses_to_overwrite_external_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        fs::write(&first, b"original").unwrap();
        let changes = vec![
            Change::new(first.clone(), Some(b"changed".to_vec())).unwrap(),
            Change::new(second.clone(), Some(b"created".to_vec())).unwrap(),
        ];
        let error = commit_with_apply(&root, "test", changes, |path, bytes, mode| {
            if path == second {
                fs::write(&first, b"external").unwrap();
                anyhow::bail!("injected write failure");
            }
            fsutil::apply(path, bytes, mode)
        })
        .unwrap_err();
        assert!(error.to_string().contains("部分文件无法恢复"));
        assert_eq!(fs::read(first).unwrap(), b"external");
        assert!(!second.exists());
        assert!(
            fs::read_to_string(root.join("audit.jsonl"))
                .unwrap()
                .contains("recovery-required")
        );
    }

    #[test]
    fn changed_inputs_are_rejected_before_any_write() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("config");
        fs::write(&path, b"original").unwrap();
        let changes = vec![Change::new(path.clone(), Some(b"changed".to_vec())).unwrap()];
        fs::write(&path, b"external").unwrap();
        assert!(commit(&root, "test", changes).is_err());
        assert_eq!(fs::read(path).unwrap(), b"external");
        assert!(!root.join("audit.jsonl").exists());
    }

    #[test]
    fn failed_batch_restores_deleted_files_and_removes_created_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let deleted = root.join("deleted");
        let created = root.join("created");
        let failing = root.join("failing");
        fs::write(&deleted, b"original").unwrap();
        let changes = vec![
            Change::new(deleted.clone(), None).unwrap(),
            Change::new(created.clone(), Some(b"new".to_vec())).unwrap(),
            Change::new(failing.clone(), Some(b"new".to_vec())).unwrap(),
        ];
        let error = commit_with_apply(&root, "test", changes, |path, bytes, mode| {
            if path == failing {
                anyhow::bail!("injected write failure");
            }
            fsutil::apply(path, bytes, mode)
        })
        .unwrap_err();
        assert!(error.to_string().contains("已恢复"));
        assert_eq!(fs::read(deleted).unwrap(), b"original");
        assert!(!created.exists() && !failing.exists());
    }

    #[test]
    fn failed_compensation_reports_incomplete_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        fs::write(&first, b"original").unwrap();
        let changes = vec![
            Change::new(first.clone(), Some(b"changed".to_vec())).unwrap(),
            Change::new(second.clone(), Some(b"new".to_vec())).unwrap(),
        ];
        let mut calls = 0;
        let error = commit_with_apply(&root, "test", changes, |path, bytes, mode| {
            calls += 1;
            if calls > 1 {
                anyhow::bail!("injected unavailable filesystem");
            }
            fsutil::apply(path, bytes, mode)
        })
        .unwrap_err();
        assert!(error.to_string().contains("部分文件无法恢复"));
        assert!(error.to_string().contains("恢复"));
        assert_eq!(fs::read(first).unwrap(), b"changed");
        assert!(!second.exists());
    }

    #[test]
    fn recovery_audit_failure_is_returned_with_the_original_error() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let target = root.join("target");
        fs::write(&target, b"original").unwrap();
        let changes = vec![Change::new(target.clone(), Some(b"changed".to_vec())).unwrap()];
        let audit_path = root.join("audit.jsonl");
        let mut calls = 0;
        let error = commit_with_apply(&root, "test", changes, |path, bytes, mode| {
            calls += 1;
            fsutil::apply(path, bytes, mode)?;
            if calls == 1 {
                fs::remove_file(&audit_path)?;
                fs::create_dir(&audit_path)?;
                anyhow::bail!("injected write failure")
            }
            Ok(())
        })
        .unwrap_err();
        let text = format!("{error:#}");
        assert!(text.contains("injected write failure"));
        assert!(text.contains("已写入的文件已恢复"), "{text}");
        assert!(text.contains("写入恢复审计记录失败"), "{text}");
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(audit_path.is_dir());
    }

    #[test]
    fn recovery_check_errors_are_reported_instead_of_being_treated_as_external_edits() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let target = root.join("target");
        fs::write(&target, b"original").unwrap();
        let changes = vec![Change::new(target.clone(), Some(b"changed".to_vec())).unwrap()];
        let error = commit_with_apply(&root, "test", changes, |path, bytes, mode| {
            fsutil::apply(path, bytes, mode)?;
            fs::remove_file(path)?;
            fs::create_dir(path)?;
            anyhow::bail!("injected write failure")
        })
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("恢复检查详情"), "{text}");
        assert!(text.contains("目标不是普通文件"), "{text}");
        assert!(target.is_dir());
    }

    #[test]
    fn recovery_verification_mismatch_is_reported_separately_from_external_change() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let target = root.join("target");
        fs::write(&target, b"original").unwrap();
        let changes = vec![Change::new(target.clone(), Some(b"changed".to_vec())).unwrap()];
        let mut calls = 0;
        let error = commit_with_apply(&root, "test", changes, |path, bytes, mode| {
            calls += 1;
            fsutil::apply(path, bytes, mode)?;
            if calls == 1 {
                anyhow::bail!("injected write failure")
            }
            fs::write(path, b"external-after-restore")?;
            Ok(())
        })
        .unwrap_err();
        let text = error.to_string();
        assert!(text.contains("后校验不一致"), "{text}");
        assert!(text.contains("文件可能在恢复期间被修改"), "{text}");
        assert_eq!(fs::read(&target).unwrap(), b"external-after-restore");
    }
}
