#[cfg(unix)]
use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::path::Path;

#[cfg(unix)]
use anyhow::{Context, Result};
#[cfg(unix)]
use tokio::process::Command;

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnixProcessInfo {
    pub process_id: u32,
    pub parent_process_id: u32,
    pub process_group_id: u32,
    pub start_time: String,
    pub command: String,
}

#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnixProcessIdentity {
    start_time: String,
    command: String,
}

#[cfg(unix)]
pub async fn unix_process_snapshot() -> Result<Vec<UnixProcessInfo>> {
    let output = Command::new("ps")
        .env("LC_ALL", "C")
        .args(["-axo", "pid=,ppid=,pgid=,lstart=,command="])
        .output()
        .await
        .context("枚举进程树失败")?;
    if !output.status.success() {
        anyhow::bail!("枚举进程树失败：ps 返回 {}", output.status);
    }
    Ok(parse_unix_process_snapshot(&output.stdout))
}

#[cfg(unix)]
pub fn parse_unix_process_snapshot(output: &[u8]) -> Vec<UnixProcessInfo> {
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(parse_unix_process_line)
        .collect()
}

#[cfg(unix)]
fn parse_unix_process_line(line: &str) -> Option<UnixProcessInfo> {
    let (process_id, remainder) = take_process_field(line)?;
    let (parent_process_id, remainder) = take_process_field(remainder)?;
    let (process_group_id, mut remainder) = take_process_field(remainder)?;
    let mut start_time_parts = Vec::with_capacity(5);
    for _ in 0..5 {
        let (part, next) = take_process_field(remainder)?;
        start_time_parts.push(part);
        remainder = next;
    }
    let command = remainder;
    let command = command.trim_start();
    if command.is_empty() {
        return None;
    }
    Some(UnixProcessInfo {
        process_id: process_id.parse().ok()?,
        parent_process_id: parent_process_id.parse().ok()?,
        process_group_id: process_group_id.parse().ok()?,
        start_time: start_time_parts.join(" "),
        command: command.to_string(),
    })
}

#[cfg(unix)]
fn take_process_field(value: &str) -> Option<(&str, &str)> {
    let value = value.trim_start();
    let separator = value.find(char::is_whitespace)?;
    let (field, remainder) = value.split_at(separator);
    (!field.is_empty()).then_some((field, remainder))
}

#[cfg(unix)]
pub fn process_ids_with_descendants(
    processes: &[UnixProcessInfo],
    roots: impl IntoIterator<Item = u32>,
    excluded_process_id: u32,
) -> HashSet<u32> {
    let mut process_ids: HashSet<u32> = roots
        .into_iter()
        .filter(|process_id| *process_id > 1 && *process_id != excluded_process_id)
        .collect();
    if process_ids.is_empty() {
        return process_ids;
    }
    // 单趟构建 ppid -> children 邻接表后做队列 BFS，将 O(D * P) 固定点循环降为 O(P)。
    let mut children_by_ppid: HashMap<u32, Vec<u32>> = HashMap::with_capacity(processes.len());
    for process in processes {
        // Olem 另建进程组供多个宿主共享，保留后台进程及其启动的项目检查。
        if process.process_group_id == process.process_id
            && process
                .command
                .split_once(" daemon --root ")
                .is_some_and(|(path, _)| {
                    Path::new(path)
                        .file_name()
                        .is_some_and(|name| name == "olem")
                })
        {
            continue;
        }
        if process.process_id > 1 && process.process_id != excluded_process_id {
            children_by_ppid
                .entry(process.parent_process_id)
                .or_default()
                .push(process.process_id);
        }
    }
    let mut queue: std::collections::VecDeque<u32> = process_ids.iter().copied().collect();
    while let Some(pid) = queue.pop_front() {
        if let Some(children) = children_by_ppid.get(&pid) {
            for &child in children {
                if process_ids.insert(child) {
                    queue.push_back(child);
                }
            }
        }
    }
    process_ids
}

#[cfg(unix)]
pub fn identities_for_process_ids(
    processes: &[UnixProcessInfo],
    process_ids: &HashSet<u32>,
) -> HashMap<u32, UnixProcessIdentity> {
    processes
        .iter()
        .filter(|process| process_ids.contains(&process.process_id))
        .map(|process| {
            (
                process.process_id,
                UnixProcessIdentity {
                    start_time: process.start_time.clone(),
                    command: process.command.clone(),
                },
            )
        })
        .collect()
}

#[cfg(unix)]
pub fn matching_process_ids(
    processes: &[UnixProcessInfo],
    identities: &HashMap<u32, UnixProcessIdentity>,
) -> HashSet<u32> {
    processes
        .iter()
        .filter_map(|process| {
            let identity = identities.get(&process.process_id)?;
            (identity.start_time == process.start_time && identity.command == process.command)
                .then_some(process.process_id)
        })
        .collect()
}

/// 在进程列表循环外预解析一次 `fs::canonicalize`，消除遍历全系统进程表时的数千次重复系统调用。
#[cfg(unix)]
pub struct CanonicalPathMatcher {
    candidates: Vec<String>,
}

#[cfg(unix)]
impl CanonicalPathMatcher {
    pub fn new(path: &Path) -> Self {
        let mut candidates = vec![path.to_string_lossy().into_owned()];
        if let Ok(canonical) = std::fs::canonicalize(path)
            && canonical != path
        {
            candidates.push(canonical.to_string_lossy().into_owned());
        }
        Self { candidates }
    }

    pub fn matches_command(&self, command: &str) -> bool {
        self.candidates.iter().any(|candidate| {
            command == candidate
                || command
                    .strip_prefix(candidate.as_str())
                    .is_some_and(|rest| {
                        rest.starts_with(std::path::MAIN_SEPARATOR)
                            || rest.chars().next().is_some_and(char::is_whitespace)
                    })
        })
    }
}

#[cfg(all(unix, test))]
pub fn command_uses_path(command: &str, path: &Path) -> bool {
    CanonicalPathMatcher::new(path).matches_command(command)
}

#[cfg(any(target_os = "macos", all(unix, test)))]
pub fn command_has_argument(command: &str, argument: &str) -> bool {
    if argument.is_empty() {
        return false;
    }
    command.match_indices(argument).any(|(index, value)| {
        let before = &command[..index];
        let after = &command[index + value.len()..];
        before.chars().next_back().is_none_or(char::is_whitespace)
            && after.chars().next().is_none_or(char::is_whitespace)
    })
}

/// 仅探测进程是否存活（`kill(pid, 0)`）。EPERM 说明进程存在但无权限，
/// 同样视为存活。
#[cfg(unix)]
pub fn unix_process_alive(process_id: u32) -> bool {
    let Ok(process_id) = libc::pid_t::try_from(process_id) else {
        return false;
    };
    let result = unsafe { libc::kill(process_id, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(unix)]
pub fn signal_processes(process_ids: &HashSet<u32>, signal: libc::c_int) -> Result<()> {
    let mut first_error = None;
    for process_id in process_ids {
        let Ok(process_id) = libc::pid_t::try_from(*process_id) else {
            continue;
        };
        if unsafe { libc::kill(process_id, signal) } == 0 {
            continue;
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) && first_error.is_none() {
            first_error = Some(error);
        }
    }
    match first_error {
        Some(error) => Err(error).context("终止进程树失败"),
        None => Ok(()),
    }
}

#[cfg(unix)]
pub fn signal_process_group(process_group_id: Option<u32>, signal: libc::c_int) -> Result<()> {
    let Some(process_group_id) = process_group_id.filter(|value| *value > 1) else {
        return Ok(());
    };
    let Ok(process_group_id) = libc::pid_t::try_from(process_group_id) else {
        return Ok(());
    };
    if unsafe { libc::kill(-process_group_id, signal) } == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(error).context("终止进程组失败")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn snapshot_parser_preserves_commands_with_spaces() {
        assert_eq!(
            parse_unix_process_snapshot(
                b"  100     1   100 Thu Jul 23 19:23:12 2026 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT --flag\n\
                  101   100   101 Thu Jul 23 19:23:13 2026 node ./mcp/server.mjs\n\
                  invalid row\n"
            ),
            vec![
                UnixProcessInfo {
                    process_id: 100,
                    parent_process_id: 1,
                    process_group_id: 100,
                    start_time: "Thu Jul 23 19:23:12 2026".to_string(),
                    command: "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT --flag".to_string(),
                },
                UnixProcessInfo {
                    process_id: 101,
                    parent_process_id: 100,
                    process_group_id: 101,
                    start_time: "Thu Jul 23 19:23:13 2026".to_string(),
                    command: "node ./mcp/server.mjs".to_string(),
                },
            ]
        );
    }

    #[test]
    fn descendants_follow_the_complete_parent_chain() {
        let processes = parse_unix_process_snapshot(
            b"100 1 100 Thu Jul 23 19:23:12 2026 /app/Codex\n\
              101 100 100 Thu Jul 23 19:23:13 2026 /app/Codex Helper\n\
              102 101 102 Thu Jul 23 19:23:14 2026 node ./mcp/server.mjs\n\
              200 1 200 Thu Jul 23 19:23:15 2026 unrelated\n",
        );
        assert_eq!(
            process_ids_with_descendants(&processes, [100], 999),
            HashSet::from([100, 101, 102])
        );
    }

    #[test]
    fn path_match_requires_a_path_or_argument_boundary() {
        let app = Path::new("/Applications/ChatGPT.app");
        assert!(command_uses_path(
            "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT --flag",
            app
        ));
        assert!(!command_uses_path(
            "/Applications/ChatGPT.app-copy/Contents/MacOS/ChatGPT",
            app
        ));
    }

    #[test]
    fn argument_match_requires_token_boundaries() {
        assert!(command_has_argument(
            "/app/Codex --inspect-brk=127.0.0.1:1234 --flag",
            "--inspect-brk=127.0.0.1:1234"
        ));
        assert!(!command_has_argument(
            "/app/Codex --other=--inspect-brk=127.0.0.1:1234",
            "--inspect-brk=127.0.0.1:1234"
        ));
    }

    #[test]
    fn identity_check_rejects_a_reused_process_id() {
        let original =
            parse_unix_process_snapshot(b"100 1 100 Thu Jul 23 19:23:12 2026 /app/Codex\n");
        let identities = identities_for_process_ids(&original, &HashSet::from([100]));
        let reused = parse_unix_process_snapshot(b"100 1 100 Thu Jul 23 19:24:12 2026 unrelated\n");
        assert!(matching_process_ids(&reused, &identities).is_empty());
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "opt-in process tree O(P) + single canonicalize microbenchmark"]
    fn process_tree_scan_microbenchmark() {
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path();
        let mut processes = Vec::with_capacity(1000);
        for i in 0..1000u32 {
            processes.push(UnixProcessInfo {
                process_id: 1000 + i,
                parent_process_id: if i == 0 { 1 } else { 1000 + i - 1 },
                process_group_id: 1000,
                start_time: "Thu Jul 23 19:23:12 2026".into(),
                command: format!("/usr/bin/worker-{i}"),
            });
        }
        let t0 = Instant::now();
        let mut old_hits = 0usize;
        for _ in 0..6 {
            for p in &processes {
                old_hits += usize::from(command_uses_path(&p.command, target));
            }
        }
        let old_us = t0.elapsed().as_secs_f64() * 1_000_000.0;

        let t1 = Instant::now();
        let mut new_hits = 0usize;
        for _ in 0..6 {
            let matcher = CanonicalPathMatcher::new(target);
            for p in &processes {
                new_hits += usize::from(matcher.matches_command(&p.command));
            }
            let ids = process_ids_with_descendants(&processes, [1000], 99999);
            assert_eq!(ids.len(), 1000);
        }
        let new_us = t1.elapsed().as_secs_f64() * 1_000_000.0;
        assert_eq!(old_hits, new_hits);
        println!(
            "PROCESS_TREE_BENCH per_proc_canonicalize_us={old_us:.1} hoisted_bfs_us={new_us:.1} speedup={:.2}x",
            old_us / new_us.max(0.1)
        );
    }
}
