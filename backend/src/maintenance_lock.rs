use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;

const LOCK_DIRS: [&str; 2] = [
    "tmp/provider-sync.lock",
    "tmp/codey-session-index-cleanup.lock",
];
const UNKNOWN_OWNER_STALE_AFTER: Duration = Duration::from_secs(60 * 60);
// 2020-01-01T00:00:00Z in ms: distinguishes real epoch-ms timestamps from legacy/test sentinels.
const MIN_REAL_STARTED_AT_MS: u64 = 1_577_836_800_000;
const PID_REUSE_CLOCK_SKEW_MS: u64 = 60_000;

#[derive(Debug, Deserialize)]
struct LockOwner {
    pid: u32,
    #[serde(default, rename = "startedAt")]
    started_at: Option<u64>,
}

/// Removes maintenance locks whose recorded owner no longer exists.
///
/// Both maintenance jobs use directory locks so a hard-killed Codey process
/// can leave a lock behind forever. Valid locks owned by a running process are
/// preserved. A lock with unreadable ownership metadata is only removed after
/// a conservative grace period, avoiding the create-dir/write-owner race.
pub fn recover_stale_locks(home: &Path) -> Result<Vec<PathBuf>> {
    let mut recovered = Vec::new();
    for relative in LOCK_DIRS {
        let path = home.join(relative);
        if recover_stale_lock(&path)? {
            recovered.push(path);
        }
    }
    Ok(recovered)
}

fn recover_stale_lock(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }

    let owner = fs::read(path.join("owner.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<LockOwner>(&bytes).ok());
    let stale = match owner {
        Some(owner) => !owner_process_is_alive(&owner),
        None => lock_age(path).is_some_and(|age| age >= UNKNOWN_OWNER_STALE_AFTER),
    };
    if !stale {
        return Ok(false);
    }

    fs::remove_dir_all(path).with_context(|| format!("清理陈旧维护锁失败：{}", path.display()))?;
    Ok(true)
}

fn lock_age(path: &Path) -> Option<Duration> {
    fs::metadata(path).ok()?.modified().ok()?.elapsed().ok()
}

fn owner_process_is_alive(owner: &LockOwner) -> bool {
    if !process_is_running(owner.pid) {
        return false;
    }
    // 防止操作系统复用已退出进程的 PID 永久卡死陈旧锁：若活进程启动时间远晚于锁记录时间，判定为 PID 复用。
    if let (Some(recorded_ms), Some(live_start_ms)) = (
        owner.started_at.filter(|&ts| ts >= MIN_REAL_STARTED_AT_MS),
        process_started_at_ms(owner.pid),
    ) && live_start_ms > recorded_ms.saturating_add(PID_REUSE_CLOCK_SKEW_MS)
    {
        return false;
    }
    true
}

#[cfg(target_os = "macos")]
fn process_started_at_ms(pid: u32) -> Option<u64> {
    let pid = i32::try_from(pid).ok()?;
    if pid <= 0 {
        return None;
    }
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let expected = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            expected,
        )
    };
    if written < expected {
        return None;
    }
    Some(
        info.pbi_start_tvsec
            .saturating_mul(1000)
            .saturating_add(info.pbi_start_tvusec / 1000),
    )
}

#[cfg(not(target_os = "macos"))]
fn process_started_at_ms(_pid: u32) -> Option<u64> {
    None
}

#[cfg(unix)]
pub(crate) fn process_is_running(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    let result = unsafe { libc::kill(pid, 0) };
    if result == 0 {
        return true;
    }
    matches!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::EPERM)
    )
}

#[cfg(windows)]
pub(crate) fn process_is_running(pid: u32) -> bool {
    pid != 0 && codey_runtime_core::windows_process_is_running(pid).unwrap_or(true)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn process_is_running(_pid: u32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn create_lock(home: &Path, relative: &str, pid: u32) -> PathBuf {
        let path = home.join(relative);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("owner.json"),
            serde_json::to_vec(&json!({"pid": pid, "startedAt": 1})).unwrap(),
        )
        .unwrap();
        path
    }

    #[test]
    fn removes_locks_owned_by_a_dead_process() {
        let temp = tempfile::tempdir().unwrap();
        let provider = create_lock(temp.path(), LOCK_DIRS[0], u32::MAX);
        let index = create_lock(temp.path(), LOCK_DIRS[1], u32::MAX);

        let recovered = recover_stale_locks(temp.path()).unwrap();

        assert_eq!(recovered, vec![provider.clone(), index.clone()]);
        assert!(!provider.exists());
        assert!(!index.exists());
    }

    #[test]
    fn preserves_a_lock_owned_by_the_current_process() {
        let temp = tempfile::tempdir().unwrap();
        let path = create_lock(temp.path(), LOCK_DIRS[0], std::process::id());

        let recovered = recover_stale_locks(temp.path()).unwrap();

        assert!(recovered.is_empty());
        assert!(path.exists());
    }

    #[test]
    fn preserves_a_recent_lock_without_owner_metadata() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(LOCK_DIRS[0]);
        fs::create_dir_all(&path).unwrap();

        let recovered = recover_stale_locks(temp.path()).unwrap();

        assert!(recovered.is_empty());
        assert!(path.exists());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn recovers_lock_when_live_pid_was_reused_after_lock_timestamp() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(LOCK_DIRS[0]);
        fs::create_dir_all(&path).unwrap();
        // 使用当前活进程 PID，但写入远早于当前进程启动时间的真实纪元毫秒时间戳，模拟 PID 复用。
        let stale_ts = MIN_REAL_STARTED_AT_MS + 1000;
        fs::write(
            path.join("owner.json"),
            serde_json::to_vec(&json!({"pid": std::process::id(), "startedAt": stale_ts})).unwrap(),
        )
        .unwrap();

        let recovered = recover_stale_locks(temp.path()).unwrap();
        assert_eq!(recovered, vec![path.clone()]);
        assert!(!path.exists());
    }
}
