//! 只读 Codex 本地索引，按已完成的调用 ID 去重。Olem 的收益事件不能代表调用次数。
use super::{ToolCalls, olem, open_stats_db, workspace_key};
use crate::sqlite_util::THREAD_HISTORY_DB;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use toml_edit::{DocumentMut, Item};

#[derive(Default)]
pub(super) struct History {
    pub calls: ToolCalls,
    pub subdirs: HashMap<PathBuf, PathBuf>,
    pub warning: Option<String>,
}

fn index_dir(home: &Path, doc: &DocumentMut) -> Result<Option<PathBuf>> {
    let configured = doc
        .get("sqlite_home")
        .and_then(Item::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|p| home.join(p))
        .or_else(|| {
            std::env::var_os("CODEX_SQLITE_HOME")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
        });
    let mut dir = configured.as_deref().unwrap_or(home).to_owned();
    ensure!(olem::local_path(&dir), "Codex 索引目录不是本机绝对路径");
    if !dir.join(THREAD_HISTORY_DB).try_exists()? {
        if configured.is_some() {
            return Ok(None);
        }
        dir = home.join("sqlite");
        if !dir.join(THREAD_HISTORY_DB).try_exists()? {
            return Ok(None);
        }
        crate::fs_util::ensure_managed_non_symlink_path(home, &dir)?;
    }
    // SQLite NOFOLLOW 也拒绝父路径里的链接，如 macOS 的 /var。只解析配置的目录。
    Ok(Some(dir.canonicalize()?))
}

fn thread_cwd(db: &Connection, thread: &str) -> Result<Option<PathBuf>> {
    let cwd: Option<String> = db
        .prepare_cached("SELECT cwd FROM threads WHERE id=?1")?
        .query_row([thread], |row| row.get(0))
        .optional()?;
    Ok(cwd.map(PathBuf::from))
}

pub(super) fn read(
    home: &Path,
    doc: &DocumentMut,
    projects: &HashMap<PathBuf, bool>,
) -> Result<Option<History>> {
    let Some(dir) = index_dir(home, doc)? else {
        return Ok(None);
    };
    let aliases: HashSet<_> = doc
        .get("mcp_servers")
        .and_then(Item::as_table_like)
        .into_iter()
        .flat_map(|servers| servers.iter())
        .filter_map(|(id, server)| olem::is_olem_server(server).then_some(id))
        .collect();
    let connection = open_stats_db(&dir.join(THREAD_HISTORY_DB), "thread_items")?;
    let mut statement = connection.prepare(
        "SELECT item_id, thread_id, json_extract(item_json, '$.tool'), json_extract(item_json, '$.server'),
                CASE WHEN json_type(item_json, '$.arguments') = 'text' THEN
                    CASE WHEN json_valid(json_extract(item_json, '$.arguments')) THEN
                        json_extract(json_extract(item_json, '$.arguments'), '$.cwd') ELSE 0 END
                ELSE json_extract(item_json, '$.arguments.cwd') END
           FROM thread_items
          WHERE item_type = 'mcpToolCall' AND json_valid(item_json)
            AND json_extract(item_json, '$.status') = 'completed'
            AND json_extract(item_json, '$.tool') GLOB 'olem_*'",
    )?;
    let mut rows = statement.query([])?;
    let mut history = History::default();
    let mut seen = HashSet::new();
    let state = std::cell::OnceCell::new();
    let mut thread_dirs = HashMap::new();
    let mut project_servers = HashMap::new();
    let mut outside_projects = false;
    while let Some(row) = rows.next()? {
        let Ok(server) = row.get_ref(3)?.as_str() else {
            continue;
        };
        let known_server = server.eq_ignore_ascii_case("olem") || aliases.contains(server);
        let count = match row.get_ref(2)?.as_str()? {
            "olem_explore" => &mut history.calls.explore,
            "olem_apply" => &mut history.calls.apply,
            "olem_impact" => &mut history.calls.impact,
            "olem_verify" => &mut history.calls.verify,
            "olem_code_mode" => &mut history.calls.code_mode,
            "olem_exec" => &mut history.calls.exec,
            _ => continue,
        };
        let id = row.get_ref(0)?.as_str()?;
        if id.is_empty() || seen.contains(id) {
            continue;
        }
        let mut cwd = match row.get_ref(4)? {
            rusqlite::types::ValueRef::Null => PathBuf::new(),
            rusqlite::types::ValueRef::Text(path) => PathBuf::from(std::str::from_utf8(path)?),
            _ => {
                history.warning = Some("部分调用的工作目录格式无效，未计入次数。".into());
                continue;
            }
        };
        if !cwd.is_absolute() {
            // 有明确的绝对目录时绝不改用会话目录，防止把跨项目调用算入当前项目。
            let thread = row.get_ref(1)?.as_str()?;
            let db = state.get_or_init(|| open_stats_db(&dir.join("state_5.sqlite"), "threads"));
            let base = thread_dirs
                .entry(thread.to_owned())
                .or_insert_with(|| match db {
                    Ok(db) => thread_cwd(db, thread).map_err(|e| e.to_string()),
                    Err(error) => Err(error.to_string()),
                });
            let base = match base {
                Ok(Some(base)) => base,
                Ok(None) => {
                    history.warning = Some("部分调用缺少工作目录和会话目录，未计入次数。".into());
                    continue;
                }
                Err(error) => {
                    history.warning =
                        Some(format!("部分调用缺少工作目录，无法读取会话目录：{error}"));
                    continue;
                }
            };
            cwd = base.join(cwd);
        }
        if !olem::local_path(&cwd) || cwd.components().any(|c| c == Component::ParentDir) {
            continue;
        }
        let cwd = workspace_key(cwd);
        let Some((root, true)) = cwd.ancestors().find_map(|p| projects.get_key_value(p)) else {
            outside_projects |= known_server;
            continue;
        };
        if !known_server {
            // 项目配置的服务别名只能用于该项目，不能影响其他工作区的同名服务。
            let configured = project_servers.entry(root).or_insert_with(|| {
                olem::inspect_project(home, root).map(|status| status.server_id)
            });
            match configured {
                Ok(id) if id.as_deref() == Some(server) => (),
                Ok(_) => continue,
                Err(error) => {
                    history.warning = Some(format!("部分项目的 Olem 服务配置无法确认：{error}"));
                    continue;
                }
            }
        }
        if &cwd != root {
            history.subdirs.insert(cwd, root.clone());
        }
        seen.insert(id.to_owned());
        *count += 1;
    }
    if seen.is_empty() {
        if let Some(message) = history.warning {
            anyhow::bail!(message);
        }
        if outside_projects {
            history.warning = Some("调用记录中的工作目录与已信任的项目不匹配，未计入次数。".into());
        }
    }
    Ok(Some(history))
}
