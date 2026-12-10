use anyhow::{Context, Result};

#[cfg(any(windows, test))]
use std::collections::HashMap;
#[cfg(any(unix, windows, test))]
use std::collections::HashSet;
#[cfg(any(unix, windows, test))]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;
use std::time::SystemTime;

/// Stops every other Codey process and its descendants during final shutdown.
/// The caller remains alive long enough to stop its owned Codex tree and
/// restore temporary configuration before invoking this function.
///
/// On Windows a newly opened desktop instance waits for this one to finish
/// shutting down, so desktop instances and processes started after
/// `shutdown_started_at` are left alone.
pub(crate) async fn terminate_other_codey_processes_since(
    shutdown_started_at: SystemTime,
) -> Result<usize> {
    #[cfg(unix)]
    {
        let _ = shutdown_started_at;
        terminate_other_unix_codey_processes().await
    }

    #[cfg(windows)]
    {
        terminate_other_windows_codey_processes(shutdown_started_at).await
    }
}

#[cfg(unix)]
async fn terminate_other_unix_codey_processes() -> Result<usize> {
    let executable_path = std::env::current_exe().context("读取当前 Codey 可执行文件路径失败")?;
    let current_pid = std::process::id();
    let initial_snapshot = crate::process_tree::unix_process_snapshot().await?;
    let roots = unix_codey_root_process_ids(&initial_snapshot, &executable_path, current_pid);
    if roots.is_empty() {
        return Ok(0);
    }
    let initial_targets =
        crate::process_tree::process_ids_with_descendants(&initial_snapshot, roots, current_pid);
    let targets =
        crate::process_tree::identities_for_process_ids(&initial_snapshot, &initial_targets);

    // 身份集合来自同一份初始快照，直接对其匹配结果发 SIGTERM；已退出的
    // 进程只会得到无害的 ESRCH。
    let initial_matches = crate::process_tree::matching_process_ids(&initial_snapshot, &targets);
    crate::process_tree::signal_processes(&initial_matches, libc::SIGTERM)?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    // 等待阶段只用 kill(0) 探测存活，不再每 50ms fork 一次 ps；PID 复用只会
    // 让等待更保守。真正强杀前再用一次完整快照复核启动身份。
    let mut alive = initial_matches;
    loop {
        tokio::time::sleep(Duration::from_millis(50)).await;
        alive.retain(|process_id| crate::process_tree::unix_process_alive(*process_id));
        if alive.is_empty() || tokio::time::Instant::now() >= deadline {
            break;
        }
    }
    if !alive.is_empty() {
        let snapshot = crate::process_tree::unix_process_snapshot().await?;
        let remaining = crate::process_tree::matching_process_ids(&snapshot, &targets);
        crate::process_tree::signal_processes(&remaining, libc::SIGKILL)?;
    }
    Ok(targets.len())
}

#[cfg(any(unix, windows, test))]
fn codey_owned_executable_paths(executable_path: &Path) -> Vec<PathBuf> {
    let mut paths = vec![executable_path.to_path_buf()];
    let sibling_name = if cfg!(windows) {
        "codey-fastctx.exe"
    } else {
        "codey-fastctx"
    };
    if let Some(parent) = executable_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        let fastctx_path = parent.join(sibling_name);
        if !paths.contains(&fastctx_path) {
            paths.push(fastctx_path);
        }
    }
    paths
}

#[cfg(unix)]
fn unix_codey_root_process_ids(
    processes: &[crate::process_tree::UnixProcessInfo],
    executable_path: &Path,
    current_pid: u32,
) -> HashSet<u32> {
    let owned_paths = codey_owned_executable_paths(executable_path);
    processes
        .iter()
        .filter(|process| {
            process.process_id != current_pid
                && owned_paths
                    .iter()
                    .any(|path| crate::process_tree::command_uses_path(&process.command, path))
        })
        .map(|process| process.process_id)
        .collect()
}

#[cfg(windows)]
async fn terminate_other_windows_codey_processes(shutdown_started_at: SystemTime) -> Result<usize> {
    let current_pid = std::process::id();
    let current_session = codey_runtime_core::windows_process_session_id(current_pid);
    let shutdown_started_at = windows_filetime(shutdown_started_at);
    let executable_path = std::env::current_exe().context("读取当前 Codey 可执行文件路径失败")?;
    let owned_paths = codey_owned_executable_paths(&executable_path);
    let processes = codey_runtime_core::windows_enumerate_processes()
        .context("检测待清理的 Windows Codey 进程失败")?;
    let roots = processes
        .iter()
        .filter(|process| {
            process.process_id != current_pid
                && process.executable_path.as_deref().is_some_and(|path| {
                    owned_paths.iter().any(|owned_path| {
                        codey_runtime_core::windows_process_paths_equal(path, owned_path)
                    })
                })
                && process.creation_time.is_some_and(|creation_time| {
                    started_before_shutdown(creation_time, shutdown_started_at)
                })
                && crate::launcher::windows_process_in_session(process.session_id, current_session)
                && !crate::desktop_instance::is_desktop_process(process.process_id)
        })
        .map(|process| process.process_id)
        .collect::<HashSet<_>>();
    let process_identities = processes
        .iter()
        .filter_map(|process| {
            Some((
                process.process_id,
                process.parent_process_id,
                process.creation_time?,
            ))
        })
        .collect::<Vec<_>>();
    let target_ids =
        process_ids_with_descendants_from_identities(&process_identities, roots, current_pid);
    let targets = processes
        .into_iter()
        .filter(|process| target_ids.contains(&process.process_id))
        .filter_map(|process| {
            Some((
                process.process_id,
                process.executable_path?,
                process.creation_time?,
            ))
        })
        .collect::<Vec<_>>();

    let mut terminated = 0;
    for (process_id, executable_path, creation_time) in targets {
        if codey_runtime_core::windows_terminate_process_if_matches(
            process_id,
            &executable_path,
            creation_time,
        ) {
            terminated += 1;
        }
    }
    Ok(terminated)
}

/// Converts to the FILETIME scale used by Windows process creation times.
#[cfg(any(windows, test))]
fn windows_filetime(time: SystemTime) -> Option<u64> {
    const UNIX_EPOCH_AS_FILETIME_SECONDS: u64 = 11_644_473_600;
    let since_unix = time.duration_since(std::time::UNIX_EPOCH).ok()?;
    since_unix
        .as_secs()
        .checked_add(UNIX_EPOCH_AS_FILETIME_SECONDS)?
        .checked_mul(10_000_000)?
        .checked_add(u64::from(since_unix.subsec_nanos() / 100))
}

#[cfg(any(windows, test))]
fn started_before_shutdown(creation_time: u64, shutdown_started_at: Option<u64>) -> bool {
    shutdown_started_at.is_none_or(|shutdown_started_at| creation_time < shutdown_started_at)
}

#[cfg(any(windows, test))]
fn process_ids_with_descendants_from_identities(
    processes: &[(u32, u32, u64)],
    roots: HashSet<u32>,
    excluded_process_id: u32,
) -> HashSet<u32> {
    let creation_times = processes
        .iter()
        .map(|(process_id, _, creation_time)| (*process_id, *creation_time))
        .collect::<HashMap<_, _>>();
    let mut process_ids = roots
        .into_iter()
        .filter(|process_id| {
            *process_id > 1
                && *process_id != excluded_process_id
                && creation_times.contains_key(process_id)
        })
        .collect::<HashSet<_>>();
    loop {
        let previous_len = process_ids.len();
        for (process_id, parent_process_id, creation_time) in processes {
            if *process_id > 1
                && *process_id != excluded_process_id
                && process_ids.contains(parent_process_id)
                && creation_times
                    .get(parent_process_id)
                    .is_some_and(|parent_creation_time| parent_creation_time <= creation_time)
            {
                process_ids.insert(*process_id);
            }
        }
        if process_ids.len() == previous_len {
            return process_ids;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::process_tree::{
        identities_for_process_ids, matching_process_ids, parse_unix_process_snapshot,
    };

    #[test]
    fn unix_root_filter_requires_the_current_executable_path() {
        let processes = parse_unix_process_snapshot(
            b"100 1 100 Thu Jul 23 19:23:12 2026 /Applications/Codey.app/Contents/MacOS/codey\n\
              200 1 200 Thu Jul 23 19:23:13 2026 /tmp/other/codey\n\
              300 1 300 Thu Jul 23 19:23:14 2026 /Applications/Codey.app/Contents/MacOS/codey --watch\n",
        );

        assert_eq!(
            unix_codey_root_process_ids(
                &processes,
                Path::new("/Applications/Codey.app/Contents/MacOS/codey"),
                100,
            ),
            HashSet::from([300])
        );
    }

    #[test]
    fn unix_root_filter_includes_sibling_codey_fastctx_processes() {
        let processes = parse_unix_process_snapshot(
            b"100 1 100 Thu Jul 23 19:23:12 2026 /Applications/Codey.app/Contents/MacOS/codey\n\
              200 1 200 Thu Jul 23 19:23:13 2026 /Applications/Codey.app/Contents/MacOS/codey-fastctx runtime-host\n\
              300 1 300 Thu Jul 23 19:23:14 2026 /Applications/Codey.app/Contents/MacOS/codey-fastctx --codey-fastctx-mcp\n\
              400 1 400 Thu Jul 23 19:23:15 2026 /tmp/other/codey-fastctx runtime-host\n",
        );

        assert_eq!(
            unix_codey_root_process_ids(
                &processes,
                Path::new("/Applications/Codey.app/Contents/MacOS/codey"),
                100,
            ),
            HashSet::from([200, 300])
        );
    }

    #[test]
    fn fixed_cleanup_identities_never_adopt_a_new_same_path_process() {
        let initial = parse_unix_process_snapshot(
            b"100 1 100 Thu Jul 23 19:23:12 2026 /Applications/Codey.app/Contents/MacOS/codey\n",
        );
        let identities = identities_for_process_ids(&initial, &HashSet::from([100]));
        let later = parse_unix_process_snapshot(
            b"100 1 100 Thu Jul 23 19:23:12 2026 /Applications/Codey.app/Contents/MacOS/codey\n\
              200 1 200 Thu Jul 23 19:23:13 2026 /Applications/Codey.app/Contents/MacOS/codey\n",
        );

        assert_eq!(
            matching_process_ids(&later, &identities),
            HashSet::from([100])
        );
    }

    // 【自动化测试】退出清理 - 退出开始后才启动的 Codey（如等待交接的新实例）不在清理范围
    #[test]
    fn processes_started_after_shutdown_began_are_not_cleanup_roots() {
        let shutdown = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_500);
        let shutdown_filetime = windows_filetime(shutdown).unwrap();
        assert_eq!(shutdown_filetime, 116_444_736_015_000_000);

        assert!(started_before_shutdown(
            shutdown_filetime - 1,
            Some(shutdown_filetime)
        ));
        assert!(!started_before_shutdown(
            shutdown_filetime,
            Some(shutdown_filetime)
        ));
        assert!(started_before_shutdown(shutdown_filetime + 1, None));
        assert_eq!(
            windows_filetime(std::time::UNIX_EPOCH - std::time::Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn descendant_filter_freezes_the_initial_tree_and_rejects_stale_parent_ids() {
        let initial = [
            (100, 1, 200),
            (101, 100, 201),
            (102, 101, 202),
            (200, 100, 199),
            (300, 1, 203),
        ];

        assert_eq!(
            process_ids_with_descendants_from_identities(&initial, HashSet::from([100]), 999),
            HashSet::from([100, 101, 102])
        );
    }
}
