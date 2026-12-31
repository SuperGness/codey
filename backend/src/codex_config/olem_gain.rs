mod history;

use super::{olem, read_codex_config_document};
use crate::fs_util::{is_symlink_or_reparse_point, read_bounded};
#[cfg(test)]
use crate::sqlite_util::THREAD_HISTORY_DB;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OlemGain {
    project_count: usize,
    event_count: u64,
    duplicate_read_saved_bytes: u64,
    log_saved_bytes: u64,
    incomplete: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    no_trusted_projects: bool,
    tool_calls: Option<ToolCalls>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_error: Option<String>,
}

#[derive(Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolCalls {
    explore: u64,
    apply: u64,
    impact: u64,
    verify: u64,
    code_mode: u64,
    exec: u64,
}

pub(crate) fn query_olem_gain(home: &Path) -> Result<OlemGain> {
    let doc = read_codex_config_document(&home.join("config.toml"))?;
    let mut projects = HashMap::new();
    for (root, trusted) in olem::project_trust(&doc) {
        // 同一路径的不同写法发生冲突时，保留明确的不信任设置。
        projects
            .entry(workspace_key(root.to_owned()))
            .and_modify(|v| *v &= trusted)
            .or_insert(trusted);
    }
    let mut roots: HashSet<_> = projects
        .iter()
        .filter_map(|(root, &trusted)| trusted.then_some(root.clone()))
        .collect();
    if roots.is_empty() {
        return Ok(OlemGain {
            no_trusted_projects: true,
            ..Default::default()
        });
    }
    let history = history::read(home, &doc, &projects);
    let mut incomplete = false;
    if let Ok(Some(records)) = &history {
        // 只补充已完成调用使用过的可信子目录，不遍历整个项目，也不跟随子目录链接。
        for (cwd, root) in &records.subdirs {
            match crate::fs_util::ensure_managed_non_symlink_path(root, cwd) {
                Ok(meta) if meta.is_dir() => {
                    roots.insert(cwd.clone());
                }
                Ok(_) => (),
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(_) => incomplete = true,
            }
        }
    }
    let mut gain = collect(roots.iter().map(PathBuf::as_path), &workspace_cache())?;
    gain.incomplete |= incomplete;
    match history {
        Ok(Some(records)) => {
            gain.tool_calls = Some(records.calls);
            gain.tool_call_error = records.warning;
        }
        Ok(None) => (),
        Err(error) => gain.tool_call_error = Some(format!("无法读取 Codex 工具调用记录：{error}")),
    }
    Ok(gain)
}

fn collect<'a>(projects: impl Iterator<Item = &'a Path>, cache: &Path) -> Result<OlemGain> {
    let mut gain = OlemGain::default();
    let mut common_dirs = HashSet::new();
    let mut non_git = HashSet::new();
    for project in projects {
        let root = match project.canonicalize() {
            Ok(root) => root,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                gain.incomplete = true;
                continue;
            }
        };
        match git_common_dir(&root) {
            Ok(Some(dir)) => {
                common_dirs.insert(dir);
            }
            Ok(None) => {
                non_git.insert(workspace_key(root));
            }
            Err(_) => gain.incomplete = true,
        }
    }
    if !non_git.is_empty() {
        // Olem 无法写入主缓存时，会把非 Git 工作区放到系统临时目录。
        let temporary = std::env::temp_dir().join("olem-workspaces");
        for base in [cache, temporary.as_path()] {
            if non_git.is_empty() {
                break;
            }
            // macOS 临时目录常以 /var 开头，先解析缓存根目录，保留对下层链接的限制。
            match base.canonicalize().and_then(fs::read_dir) {
                Ok(entries) => {
                    for entry in entries {
                        match cached_workspace(entry, &mut non_git) {
                            Ok(Some(dir)) => {
                                common_dirs.insert(dir);
                            }
                            Ok(None) => (),
                            Err(_) => gain.incomplete = true,
                        }
                        if non_git.is_empty() {
                            break;
                        }
                    }
                }
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(_) => gain.incomplete = true,
            }
        }
    }
    // 同一仓库的所有工作树共用一份统计库，子目录和链接工作树只计一次。
    for dir in common_dirs {
        match read_totals(&dir.join("olem")) {
            Ok((0, _, _)) => continue,
            Ok((events, reads, logs)) => {
                gain.event_count += events;
                gain.duplicate_read_saved_bytes = gain
                    .duplicate_read_saved_bytes
                    .checked_add(reads)
                    .context("重复读取统计超出范围")?;
                gain.log_saved_bytes = gain
                    .log_saved_bytes
                    .checked_add(logs)
                    .context("日志折叠统计超出范围")?;
                gain.project_count += 1;
            }
            Err(_) => gain.incomplete = true,
        }
    }
    Ok(gain)
}

fn git_common_dir(root: &Path) -> Result<Option<PathBuf>> {
    for parent in root.ancestors() {
        let marker = parent.join(".git");
        let meta = match fs::symlink_metadata(&marker) {
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            other => other?,
        };
        ensure!(
            !is_symlink_or_reparse_point(&meta),
            "不读取链接的 .git 目录"
        );
        if meta.is_dir() {
            return Ok(Some(marker));
        }
        let text = String::from_utf8(read_bounded(&marker, 8192)?)?;
        let git_dir = parent.join(
            text.trim()
                .strip_prefix("gitdir:")
                .context("无效的 .git 文件")?
                .trim(),
        );
        ensure!(olem::local_path(&git_dir), "Git 目录不在本机");
        let common = git_dir.join("commondir");
        let dir = if common.try_exists()? {
            git_dir.join(String::from_utf8(read_bounded(&common, 8192)?)?.trim())
        } else {
            git_dir
        };
        ensure!(olem::local_path(&dir), "Git 公共目录不在本机");
        return Ok(Some(dir.canonicalize()?));
    }
    Ok(None)
}

fn workspace_cache() -> PathBuf {
    let configured = |key| {
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = configured("OLEM_WORKSPACE_DATA_DIR") {
        return dir;
    }
    configured("OLEM_CACHE_DIR")
        .or_else(|| {
            let base = crate::directories::BaseDirs::new()?;
            #[cfg(windows)]
            return Some(base.data_local_dir().join("olem/cache"));
            #[cfg(not(windows))]
            Some(base.cache_dir().join("olem"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("olem-cache"))
        .join("workspaces")
}

fn workspace_key(root: PathBuf) -> PathBuf {
    #[cfg(windows)]
    if let Some(path) = root.to_str() {
        return PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(path).to_lowercase());
    }
    #[cfg(target_os = "macos")]
    for prefix in ["/tmp", "/var"] {
        if let Ok(rel) = root.strip_prefix(prefix) {
            return Path::new("/private")
                .join(prefix.trim_start_matches('/'))
                .join(rel);
        }
    }
    root
}

// 非 Git 项目在用户缓存中登记。只匹配可信项目，不使用清单中的路径打开统计库。
fn cached_workspace(
    entry: std::io::Result<fs::DirEntry>,
    roots: &mut HashSet<PathBuf>,
) -> Result<Option<PathBuf>> {
    #[derive(Deserialize)]
    struct Workspace {
        worktree_root: PathBuf,
    }
    let entry = entry?;
    let name = entry.file_name();
    let id = name.to_string_lossy();
    if id.len() != 16 || !id.bytes().all(|c| c.is_ascii_hexdigit()) || !entry.file_type()?.is_dir()
    {
        return Ok(None);
    }
    let meta = entry.path().join("workspace.json");
    if !meta.try_exists()? {
        return Ok(None);
    }
    let workspace: Workspace = serde_json::from_slice(&read_bounded(&meta, 64 * 1024)?)?;
    let key = workspace_key(workspace.worktree_root);
    if !roots.contains(&key) || !entry.path().join("olem/olem.db").try_exists()? {
        return Ok(None);
    }
    roots.remove(&key);
    Ok(Some(entry.path()))
}

// 只读取 Olem 的本地计数，不启动 CLI，也不扫描宿主的会话日志。
fn read_totals(dir: &Path) -> Result<(u64, u64, u64)> {
    let db = dir.join("olem.db");
    if !db.try_exists()? {
        return Ok((0, 0, 0));
    }
    ensure!(
        !is_symlink_or_reparse_point(&fs::symlink_metadata(dir)?),
        "无效的 Olem 数据库目录"
    );
    let connection = open_stats_db(&db, "telemetry_events")?;
    Ok(connection.query_row(
        "SELECT COUNT(*), COALESCE(SUM(MAX(saved_read_bytes, 0)), 0),
                COALESCE(SUM(MAX(MAX(raw_bytes, 0) - MAX(folded_bytes, 0), 0)), 0)
           FROM telemetry_events",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?)
}

fn open_stats_db(db: &Path, table_name: &str) -> Result<Connection> {
    let meta = fs::symlink_metadata(db)?;
    ensure!(
        meta.is_file() && !is_symlink_or_reparse_point(&meta),
        "无效的统计库路径"
    );
    let connection = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    connection.busy_timeout(Duration::ZERO)?;
    connection.pragma_update(None, "trusted_schema", false)?;
    let table: String = connection.query_row(
        "SELECT type FROM pragma_table_list WHERE schema = 'main' AND name = ?1",
        [table_name],
        |row| row.get(0),
    )?;
    ensure!(table == "table", "无效的统计表 {table_name}");
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(common: &Path) -> Result<()> {
        fs::create_dir_all(common.join("olem"))?;
        Connection::open(common.join("olem/olem.db"))?.execute_batch(
            "CREATE TABLE telemetry_events(worktree_id TEXT, saved_read_bytes INTEGER, raw_bytes INTEGER, folded_bytes INTEGER);
             INSERT INTO telemetry_events VALUES ('main', 7, 100, 8), ('linked', 4, 2, 20), ('main', -1, 5, -2);",
        )?;
        Ok(())
    }

    #[test]
    fn counts_trusted_repositories_once_and_clamps_each_event() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let repo = home.join("repo");
        let linked = home.join("linked");
        let untrusted = home.join("other");
        fixture(&repo.join(".git"))?;
        fixture(&untrusted.join(".git"))?;
        fs::create_dir_all(repo.join("src"))?;
        fs::create_dir_all(repo.join(".git/worktrees/linked"))?;
        fs::write(repo.join(".git/worktrees/linked/commondir"), "../..\n")?;
        fs::create_dir(&linked)?;
        fs::write(
            linked.join(".git"),
            "gitdir: ../repo/.git/worktrees/linked\n",
        )?;
        let gain = collect([linked.as_path()].into_iter(), home)?;
        assert_eq!(gain.event_count, 3);
        fs::write(
            home.join("config.toml"),
            format!(
                "[projects.'{}']\ntrust_level='trusted'\n[projects.'{}']\ntrust_level='trusted'\n[projects.'{}']\ntrust_level='untrusted'\n",
                repo.join("src").display(),
                linked.display(),
                untrusted.display()
            ),
        )?;
        let gain = query_olem_gain(home)?;
        assert_eq!(
            serde_json::to_value(gain)?,
            serde_json::json!({
                "projectCount": 1, "eventCount": 3, "duplicateReadSavedBytes": 11,
                "logSavedBytes": 97, "incomplete": false, "toolCalls": null,
            })
        );
        Ok(())
    }

    #[test]
    fn counts_only_distinct_completed_olem_calls_in_trusted_projects() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let repo = home.join("repo");
        let nested = repo.join("private");
        fs::write(
            home.join("config.toml"),
            format!(
                "[projects.'{}']\ntrust_level='trusted'\n[projects.'{}']\ntrust_level='untrusted'\n",
                repo.display(),
                nested.display()
            ),
        )?;
        let db = Connection::open(home.join(THREAD_HISTORY_DB))?;
        db.execute_batch(
            "CREATE TABLE thread_items(thread_id TEXT, item_type TEXT, item_id TEXT, item_json TEXT);
            INSERT INTO thread_items VALUES ('t', 'userMessage', 'skip', 'unrelated message');",
        )?;
        let add = |id: &str, server: &str, tool: &str, status: &str, cwd: &Path| {
            let item = serde_json::json!({"server": server, "tool": tool, "status": status, "arguments": {"cwd": cwd}});
            db.execute(
                "INSERT INTO thread_items VALUES ('t', 'mcpToolCall', ?1, ?2)",
                [id, &item.to_string()],
            )
        };
        for tool in [
            "olem_explore",
            "olem_apply",
            "olem_impact",
            "olem_verify",
            "olem_code_mode",
            "olem_exec",
            "other",
        ] {
            add(tool, "olem", tool, "completed", &repo)?;
        }
        add("olem_apply", "olem", "olem_apply", "completed", &repo)?;
        add("olem_exec", "olem", "olem_exec", "completed", &repo)?;
        add("failed-exec", "olem", "olem_exec", "failed", &repo)?;
        add(
            "subdir",
            "olem",
            "olem_explore",
            "completed",
            &repo.join("src"),
        )?;
        add("untrusted", "olem", "olem_apply", "completed", &nested)?;
        add("outside", "olem", "olem_apply", "completed", home)?;
        add("other-server", "external", "olem_apply", "completed", &repo)?;
        for status in ["failed", "inProgress", "cancelled"] {
            add(status, "olem", "olem_apply", status, &repo)?;
        }
        let gain = query_olem_gain(home)?;
        assert_eq!(gain.event_count, 0);
        assert_eq!(gain.tool_call_error, None);
        assert_eq!(
            serde_json::to_value(gain.tool_calls)?,
            serde_json::json!({
                "explore": 2, "apply": 1, "impact": 1, "verify": 1, "codeMode": 1, "exec": 1,
            })
        );
        Ok(())
    }

    #[test]
    fn resolves_thread_cwd_and_nested_repositories_in_configured_sqlite_home() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let base = home.join("work");
        let repo = base.join("nested");
        let blocked = repo.join("private");
        fixture(&base.join(".git"))?;
        fixture(&repo.join(".git"))?;
        fixture(&blocked.join(".git"))?;
        fs::create_dir_all(repo.join("src"))?;
        fs::create_dir(base.join(".codex"))?;
        fs::write(
            base.join(".codex/config.toml"),
            "[mcp_servers.workspace_search]\ncommand='olem'\nargs=['mcp']\n",
        )?;
        let indexes = home.join("custom index");
        fs::create_dir(&indexes)?;
        fs::write(
            home.join("config.toml"),
            format!(
                "sqlite_home='{}'\n[projects.'{}']\ntrust_level='trusted'\n[projects.'{}']\ntrust_level='untrusted'\n[mcp_servers.local_search]\ncommand='olem'\nargs=['mcp']\n",
                indexes.display(),
                base.display(),
                blocked.display()
            ),
        )?;
        fs::write(home.join(THREAD_HISTORY_DB), b"wrong index")?;
        let db = Connection::open(indexes.join(THREAD_HISTORY_DB))?;
        db.execute_batch("CREATE TABLE thread_items(thread_id TEXT, item_type TEXT, item_id TEXT, item_json TEXT);
            INSERT INTO thread_items VALUES ('t','mcpToolCall','bad','{');")?;
        let state = Connection::open(indexes.join("state_5.sqlite"))?;
        state.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY, cwd TEXT);")?;
        state.execute(
            "INSERT INTO threads VALUES ('t', ?1)",
            [base.to_string_lossy().as_ref()],
        )?;
        for (id, server, args) in [
            ("implicit", "local_search", serde_json::json!({})),
            (
                "project",
                "workspace_search",
                serde_json::json!({"cwd":base}),
            ),
            ("relative", "olem", serde_json::json!({"cwd":"nested"})),
            ("relative", "olem", serde_json::json!({"cwd":"nested"})),
            (
                "text",
                "Olem",
                serde_json::json!(serde_json::json!({"cwd":repo.join("src")}).to_string()),
            ),
            ("denied", "olem", serde_json::json!({"cwd":blocked})),
            ("outside", "olem", serde_json::json!({"cwd":home})),
            (
                "parent",
                "olem",
                serde_json::json!({"cwd":"nested/../nested"}),
            ),
            ("other", "other", serde_json::json!({})),
        ] {
            let item = serde_json::json!({"server":server,"tool":"olem_explore","status":"completed","arguments":args});
            db.execute(
                "INSERT INTO thread_items VALUES ('t','mcpToolCall',?1,?2)",
                [id, &item.to_string()],
            )?;
        }
        let gain = query_olem_gain(home)?;
        assert_eq!(gain.tool_call_error, None);
        assert_eq!(gain.tool_calls.unwrap().explore, 4);
        assert_eq!(
            (
                gain.project_count,
                gain.event_count,
                gain.duplicate_read_saved_bytes,
                gain.log_saved_bytes
            ),
            (2, 6, 22, 194)
        );
        assert!(!gain.incomplete);
        Ok(())
    }

    #[test]
    fn missing_thread_metadata_preserves_other_calls_and_reports_incomplete_counts() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        assert!(query_olem_gain(home)?.no_trusted_projects);
        let repo = home.join("project");
        fs::write(
            home.join("config.toml"),
            format!("[projects.'{}']\ntrust_level='trusted'\n", repo.display()),
        )?;
        let indexes = home.join("sqlite");
        fs::create_dir(&indexes)?;
        let db = Connection::open(indexes.join(THREAD_HISTORY_DB))?;
        db.execute_batch("CREATE TABLE thread_items(thread_id TEXT, item_type TEXT, item_id TEXT, item_json TEXT);")?;
        for (id, args) in [
            ("valid", serde_json::json!({"cwd":repo})),
            ("missing", serde_json::json!({})),
        ] {
            let item = serde_json::json!({"server":"olem","tool":"olem_verify","status":"completed","arguments":args});
            db.execute(
                "INSERT INTO thread_items VALUES ('t','mcpToolCall',?1,?2)",
                [id, &item.to_string()],
            )?;
        }
        let gain = query_olem_gain(home)?;
        assert_eq!(gain.tool_calls.unwrap().verify, 1);
        assert!(gain.tool_call_error.unwrap().contains("会话目录"));
        assert!(!indexes.join("state_5.sqlite").exists());
        db.execute("DELETE FROM thread_items WHERE item_id='valid'", [])?;
        let unresolved = query_olem_gain(home)?;
        assert!(unresolved.tool_calls.is_none());
        assert!(unresolved.tool_call_error.unwrap().contains("会话目录"));
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_project_keys_match_verbatim_and_case_variants() {
        assert_eq!(
            workspace_key(PathBuf::from(r"\\?\C:\Users\Kim\Demo")),
            workspace_key(PathBuf::from("c:/users/kim/demo"))
        );
    }

    #[test]
    #[ignore = "指定 CODEY_TEST_GAIN_HOME，只读核对本地收益汇总"]
    fn local_olem_gain() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("CODEY_TEST_GAIN_HOME").context("缺少测试目录")?);
        let gain = query_olem_gain(&root)?;
        println!("{}", serde_json::to_string(&gain)?);
        Ok(())
    }

    #[test]
    fn unavailable_history_does_not_hide_savings_or_report_zero_calls() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        fixture(&home.join(".git"))?;
        fs::write(
            home.join("config.toml"),
            format!("[projects.'{}']\ntrust_level='trusted'\n", home.display()),
        )?;
        let path = home.join(THREAD_HISTORY_DB);
        assert!(query_olem_gain(home)?.tool_calls.is_none());
        assert!(!path.exists());
        fs::write(path, "invalid database")?;
        let gain = query_olem_gain(home)?;
        assert!(gain.tool_calls.is_none() && gain.tool_call_error.is_some());
        assert_eq!(gain.event_count, 3);
        Ok(())
    }

    #[test]
    fn matches_non_git_cache_and_keeps_valid_totals_on_errors() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let cache = root.join("cache");
        let broken = root.join("broken");
        fs::create_dir_all(broken.join(".git/olem"))?;
        fs::write(broken.join(".git/olem/olem.db"), "invalid")?;
        for (id, path) in [
            ("1234567890abcdef", root.clone()),
            ("0000000000000000", root.join("other")),
        ] {
            let dir = cache.join(id);
            fixture(&dir)?;
            fs::write(
                dir.join("workspace.json"),
                serde_json::json!({"worktree_root": path}).to_string(),
            )?;
        }
        let gain = collect([root.as_path(), broken.as_path()].into_iter(), &cache)?;
        assert!(gain.incomplete);
        assert_eq!((gain.project_count, gain.event_count), (1, 3));
        Ok(())
    }

    #[test]
    fn empty_query_creates_no_database() -> Result<()> {
        let temp = tempfile::tempdir()?;
        fs::create_dir(temp.path().join(".git"))?;
        let gain = collect([temp.path()].into_iter(), temp.path())?;
        assert_eq!(gain.event_count, 0);
        assert!(!gain.incomplete);
        assert!(!temp.path().join(".git/olem").exists());
        Ok(())
    }

    #[test]
    fn ignores_views_and_keeps_git_totals_when_workspace_cache_is_unreadable() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let repo = root.join("repo");
        fixture(&repo.join(".git"))?;
        let invalid = root.join("invalid");
        let dir = invalid.join(".git/olem");
        fs::create_dir_all(&dir)?;
        Connection::open(dir.join("olem.db"))?.execute_batch(
            "CREATE VIEW telemetry_events AS SELECT 999 AS saved_read_bytes, 42 AS raw_bytes, 1 AS folded_bytes;",
        )?;
        let gain = collect([invalid.as_path()].into_iter(), root)?;
        assert!(gain.incomplete);
        assert_eq!(gain.event_count, 0);
        let cache = root.join("cache");
        fs::write(&cache, "not a directory")?;
        let gain = collect([repo.as_path(), root].into_iter(), &cache)?;
        assert!(gain.incomplete);
        assert_eq!(gain.event_count, 3);
        Ok(())
    }
}
