use super::*;
use crate::subagent_gate::{HookCommands, hook_commands_for_executable};
use codey_runtime_core::config_manager::{ConfigRevision, ConfigSnapshot};

pub(super) const NAMESPACE: &str = "mcp__olem";
const HOOKS: [(&str, &str, &str); 2] = [
    ("SessionStart", "session_start", "session-start"),
    ("PreCompact", "pre_compact", "pre-compact"),
];
pub(super) const HOOK_COUNT: usize = HOOKS.len();

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OlemStatus {
    pub user_configured: bool,
    pub detection_failed: bool,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub external_server_enabled: bool,
    /// Whether the detected configuration contains an identifiable external
    /// Olem server or hook. A same-name unrelated MCP server is not enough.
    pub external_olem: bool,
    /// Whether an external Olem hook is present and may run in Codex.
    pub external_hooks: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(flatten)]
    pub component: crate::olem_manager::ComponentStatus,
}

impl OlemStatus {
    pub(crate) fn can_enable(&self) -> bool {
        self.available && !self.component.unsupported && self.configuration_allows_registration()
    }

    pub(crate) fn configuration_allows_registration(&self) -> bool {
        !self.user_configured && !self.detection_failed
    }

    pub(super) fn registration_blocker(&self) -> Option<String> {
        if self.configuration_allows_registration() {
            return None;
        }
        let scope = self
            .project_name
            .as_ref()
            .map_or_else(|| "Codex".to_owned(), |name| format!("项目 {name}"));
        Some(if self.detection_failed {
            format!("无法读取 {scope} 的配置")
        } else if let Some(id) = &self.server_id {
            format!("{scope} 已配置 MCP 服务 {id}，Codey 已跳过注册")
        } else {
            format!("{scope} 已配置 Olem 会话钩子，Codey 已跳过注册")
        })
    }
}

pub(crate) fn olem_status(home: &Path) -> Result<OlemStatus> {
    status_at(home, &crate::olem_manager::root(), &lease_marker_path())
}

pub(super) fn status_at(home: &Path, root: &Path, marker: &Path) -> Result<OlemStatus> {
    // Windows 上连续写入等长配置时，文件时间可能不变。
    let snapshot = ConfigManager::for_home(home).reload()?;
    let hooks = read_hook_file(&home.join("hooks.json"))?;
    // 用户也可能主动配置同一路径。只有当前租约记录的两个钩子才归 Codey 管理。
    let running = read_optional(marker)?
        .map(|bytes| serde_json::from_slice::<RuntimeConfigLease>(&bytes))
        .transpose()
        .context("解析 Codey 运行配置记录失败")?
        .filter(|state| state.runtime_hooks_applied && state.runtime_home == home)
        .and_then(|state| state.olem_command);
    let mut status = configuration_status(
        home,
        snapshot.document(),
        hooks.as_deref(),
        running.as_deref(),
    )?;
    crate::olem_manager::installed_status(root, running.as_deref(), &mut status);
    Ok(status)
}

fn inspect_config(
    doc: &DocumentMut,
    hooks: Option<&[u8]>,
    running: Option<&Path>,
) -> Result<OlemStatus> {
    let server = configured_server(doc)?;
    let has_hooks = has_user_hooks(doc, hooks, running)?;
    Ok(OlemStatus {
        user_configured: server.is_some() || has_hooks,
        external_olem: recognized_server_present(doc)? || has_hooks,
        external_hooks: has_hooks,
        server_id: server.map(|(id, _)| id.to_owned()),
        external_server_enabled: server.is_some_and(|(_, enabled)| enabled),
        ..OlemStatus::default()
    })
}

fn project_file(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => crate::fs_util::read_bounded(path, 4 * 1024 * 1024).map(Some),
    }
}

pub(super) fn inspect_project(home: &Path, root: &Path) -> Result<OlemStatus> {
    let dir = root.join(".codex");
    let metadata = match fs::symlink_metadata(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(OlemStatus::default()),
        result => result?,
    };
    if crate::fs_util::same_managed_dir(&dir, home) {
        return Ok(OlemStatus::default());
    }
    anyhow::ensure!(
        metadata.is_dir() && !crate::fs_util::is_symlink_or_reparse_point(&metadata),
        "无法确认项目的 .codex 目录"
    );
    let config = project_file(&dir.join("config.toml"))?.unwrap_or_default();
    let doc = parse_document(std::str::from_utf8(&config)?.trim_start_matches('\u{feff}'))?;
    let hooks = project_file(&dir.join("hooks.json"))?;
    inspect_config(&doc, hooks.as_deref(), None)
}

pub(super) fn local_path(path: &Path) -> bool {
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return false;
    }
    path.is_absolute()
}

pub(super) fn project_trust(doc: &DocumentMut) -> impl Iterator<Item = (&Path, bool)> {
    doc.get("projects")
        .and_then(Item::as_table_like)
        .into_iter()
        .flat_map(|projects| projects.iter())
        .filter_map(|(path, settings)| {
            let root = Path::new(path);
            let trusted = settings.get("trust_level").and_then(Item::as_str) == Some("trusted");
            local_path(root).then_some((root, trusted))
        })
}

// Codex 的 -c 参数会覆盖同一进程内所有项目。只读已登记的受信任项目，
// 不能把项目服务当成全局服务，也不能让某个项目的坏配置阻止其他功能启动。
pub(super) fn configuration_status(
    home: &Path,
    doc: &DocumentMut,
    hooks: Option<&[u8]>,
    running: Option<&Path>,
) -> Result<OlemStatus> {
    let global = inspect_config(doc, hooks, running)?;
    if global.user_configured {
        return Ok(global);
    }
    for (root, trusted) in project_trust(doc) {
        if !trusted {
            continue;
        }
        let project = inspect_project(home, root).unwrap_or_else(|_| OlemStatus {
            detection_failed: true,
            ..OlemStatus::default()
        });
        if !project.configuration_allows_registration() {
            return Ok(OlemStatus {
                project_name: Some(
                    root.file_name()
                        .unwrap_or(root.as_os_str())
                        .to_string_lossy()
                        .into_owned(),
                ),
                external_server_enabled: false,
                ..project
            });
        }
    }
    Ok(global)
}

fn program_name(command: &str) -> &str {
    command
        .trim()
        .trim_matches(['\'', '"'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
}

fn is_olem_program(path: &str) -> bool {
    matches!(
        program_name(path).to_ascii_lowercase().as_str(),
        "olem" | "olem.exe" | "olem.cmd" | "olem.cjs" | "olem.ps1"
    )
}

fn shell_body<'a, 'b>(command: &str, args: &'a [&'b str]) -> Option<&'a [&'b str]> {
    let launcher = program_name(command).to_ascii_lowercase();
    let option = match launcher.as_str() {
        "bash" | "sh" | "zsh" | "dash" => &["-c", "-lc", "-ic"][..],
        "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => &["-command", "-c"],
        "cmd" | "cmd.exe" => &["/c"],
        _ => return None,
    };
    let index = args
        .iter()
        .position(|arg| option.iter().any(|key| arg.eq_ignore_ascii_case(key)))?;
    let body = args.get(index + 1..)?;
    match launcher.as_str() {
        // POSIX shell 把 -c 后的额外参数作为位置参数传递。
        "bash" | "sh" | "zsh" | "dash" => body.get(..1),
        _ => Some(body),
    }
}

// 只看启动的程序和已知包装器，不把其他工具的工作目录或普通参数当成程序名。
fn olem_args<'a, 'b>(mut words: &'a [&'b str]) -> Option<&'a [&'b str]> {
    while let Some((program, rest)) = words.split_first() {
        if is_olem_program(program) {
            return Some(rest);
        }
        let launcher = program_name(program).to_ascii_lowercase();
        match launcher.as_str() {
            "exec" | "&" => words = rest,
            "env" => {
                let index = rest
                    .iter()
                    .position(|arg| !arg.starts_with('-') && !arg.contains('='))?;
                words = &rest[index..];
            }
            "node" | "node.exe" | "npx" | "npx.cmd" | "npm" | "npm.cmd" | "bunx" | "bunx.exe"
            | "pnpm" | "pnpm.cmd" | "uvx" | "uvx.exe" => {
                let index = rest
                    .iter()
                    .position(|arg| !arg.starts_with('-') && !matches!(*arg, "exec" | "dlx"))?;
                let target = rest[index];
                if is_olem_program(target)
                    || target == "@olemer/cli"
                    || target.starts_with("@olemer/cli@")
                {
                    return Some(&rest[index + 1..]);
                }
                return None;
            }
            _ => return None,
        }
    }
    None
}

fn matches_invocation(words: &[&str], hook: Option<&str>) -> bool {
    let Some(args) = olem_args(words) else {
        return false;
    };
    let Some(event) = hook else {
        return true;
    };
    let ["hook", options @ ..] = args else {
        return false;
    };
    let mut args = options.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--root" | "--host" => {
                args.next();
            }
            _ if arg.starts_with("--root=") || arg.starts_with("--host=") => {}
            _ => return arg == event,
        }
    }
    false
}

fn matches_command(words: &[&str], hook: Option<&str>) -> bool {
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    if let Some(body) = shell_body(program, args) {
        let [script] = body else {
            return matches_invocation(body, hook);
        };
        return command_words(script).is_some_and(|tokens| {
            matches_invocation(&tokens.iter().map(String::as_str).collect::<Vec<_>>(), hook)
        });
    }
    matches_invocation(words, hook)
}

fn is_olem_hook(command: &str, event: &str) -> bool {
    command_words(command).is_some_and(|tokens| {
        matches_command(
            &tokens.iter().map(String::as_str).collect::<Vec<_>>(),
            Some(event),
        )
    })
}

pub(super) fn is_olem_server(server: &Item) -> bool {
    let args = server
        .get("args")
        .and_then(Item::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    server
        .get("command")
        .and_then(Item::as_str)
        .is_some_and(|command| {
            matches_command(
                &std::iter::once(command).chain(args).collect::<Vec<_>>(),
                None,
            )
        })
}

// 同名服务会占用注册位置，但不一定是已启用的 Olem。
fn recognized_server_present(doc: &DocumentMut) -> Result<bool> {
    let Some(servers) = doc.get("mcp_servers") else {
        return Ok(false);
    };
    let servers = servers
        .as_table_like()
        .context("mcp_servers 必须是 TOML 表")?;
    Ok(servers.iter().any(|(_, server)| is_olem_server(server)))
}

pub(super) fn configured_server(doc: &DocumentMut) -> Result<Option<(&str, bool)>> {
    let Some(servers) = doc.get("mcp_servers") else {
        return Ok(None);
    };
    let servers = servers
        .as_table_like()
        .context("mcp_servers 必须是 TOML 表")?;
    let mut conflict = None;
    for (id, server) in servers.iter() {
        let recognized = is_olem_server(server);
        if recognized
            && server
                .get("enabled")
                .is_none_or(|value| value.as_bool() == Some(true))
        {
            return Ok(Some((id, true)));
        }
        if recognized || id.eq_ignore_ascii_case("olem") {
            conflict = Some((id, false));
        }
    }
    Ok(conflict)
}

fn hook_command(path: &Path, event: &str) -> HookCommands {
    hook_commands_for_executable(path, &format!("hook {event} --host codex"))
}

pub(super) fn hook_commands(path: &Path) -> [(CodeyHookSpec, HookCommands); 2] {
    HOOKS.map(|(toml_event, event_key, verb)| {
        let spec = CodeyHookSpec {
            toml_event,
            event_key,
            matcher: None,
            timeout_seconds: 5,
        };
        (spec, hook_command(path, verb))
    })
}

fn managed_handler(handler: &serde_json::Value, commands: &HookCommands) -> bool {
    handler.as_object().is_some_and(|fields| fields.len() == 4)
        && handler["type"] == "command"
        && handler["timeout"] == 5
        && handler["command"].as_str() == Some(commands.command.as_str())
        && handler["commandWindows"].as_str() == Some(commands.command_windows.as_str())
}

// Codex 同时加载 config.toml 与 hooks.json。单独配置过钩子的用户也不能重复注册。
pub(super) fn has_user_hooks(
    doc: &DocumentMut,
    json: Option<&[u8]>,
    running_binary: Option<&Path>,
) -> Result<bool> {
    let file = json
        .map(serde_json::from_slice::<serde_json::Value>)
        .transpose()
        .context("解析 Codex hooks.json 失败")?;
    if let Some(root) = &file {
        anyhow::ensure!(
            root.is_object() && root.get("hooks").is_none_or(serde_json::Value::is_object),
            "Codex hooks.json 的顶层和 hooks 必须是对象"
        );
    }
    anyhow::ensure!(
        doc.get("hooks").is_none_or(Item::is_table_like),
        "hooks 必须是 TOML 表"
    );
    let fields = ["command", "commandWindows", "command_windows"];
    for (event, _, verb) in HOOKS {
        if let Some(groups) = doc.get("hooks").and_then(|table| table.get(event)) {
            anyhow::ensure!(
                groups.is_array() || groups.is_array_of_tables(),
                "hooks.{event} 必须是数组"
            );
            for group in (0..).map_while(|i| groups.get(i)) {
                let handlers = group
                    .get("hooks")
                    .filter(|h| h.is_array() || h.is_array_of_tables())
                    .with_context(|| format!("hooks.{event} 缺少 hooks 数组"))?;
                for handler in (0..).map_while(|i| handlers.get(i)) {
                    anyhow::ensure!(
                        handler.is_table_like(),
                        "hooks.{event} 的处理项必须是 TOML 表"
                    );
                    if fields
                        .iter()
                        .filter_map(|&key| handler.get(key).and_then(Item::as_str))
                        .any(|cmd| is_olem_hook(cmd, verb))
                    {
                        return Ok(true);
                    }
                }
            }
        }
        let Some(groups) = file
            .as_ref()
            .and_then(|root| root.get("hooks"))
            .and_then(|hooks| hooks.get(event))
        else {
            continue;
        };
        let mut ours = running_binary.map(|path| hook_command(path, verb));
        for group in groups
            .as_array()
            .with_context(|| format!("hooks.json 的 {event} 必须是数组"))?
        {
            for handler in group["hooks"]
                .as_array()
                .with_context(|| format!("hooks.json 的 {event} 缺少 hooks 数组"))?
            {
                anyhow::ensure!(
                    handler.is_object(),
                    "hooks.json 的 {event} 处理项必须是对象"
                );
                if group.get("matcher").is_none()
                    && ours
                        .as_ref()
                        .is_some_and(|commands| managed_handler(handler, commands))
                {
                    ours = None;
                    continue;
                }
                if fields
                    .iter()
                    .filter_map(|&key| handler[key].as_str())
                    .any(|cmd| is_olem_hook(cmd, verb))
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn table_has_olem_hook(table: &dyn TableLike, event: &str) -> bool {
    ["command", "commandWindows", "command_windows"]
        .into_iter()
        .filter_map(|key| table.get(key).and_then(Item::as_str))
        .any(|command| is_olem_hook(command, event))
}

fn remove_olem_handler_array(item: &mut Item, event: &str, verb: &str) -> Result<bool> {
    if let Some(handlers) = item.as_array_of_tables_mut() {
        let before = handlers.len();
        handlers.retain(|handler| !table_has_olem_hook(handler, verb));
        return Ok(before != handlers.len());
    }
    if let Some(handlers) = item.as_array_mut() {
        for handler in handlers.iter() {
            anyhow::ensure!(
                handler.as_inline_table().is_some(),
                "hooks.{event} 的处理项必须是 TOML 表"
            );
        }
        let before = handlers.len();
        handlers.retain(|handler| {
            handler
                .as_inline_table()
                .is_none_or(|table| !table_has_olem_hook(table, verb))
        });
        return Ok(before != handlers.len());
    }
    anyhow::bail!("hooks.{event} 的处理项必须是数组")
}

fn remove_olem_handler_value(value: &mut Value, event: &str, verb: &str) -> Result<bool> {
    let handlers = value
        .as_array_mut()
        .with_context(|| format!("hooks.{event} 的处理项必须是数组"))?;
    for handler in handlers.iter() {
        anyhow::ensure!(
            handler.as_inline_table().is_some(),
            "hooks.{event} 的处理项必须是 TOML 表"
        );
    }
    let before = handlers.len();
    handlers.retain(|handler| {
        handler
            .as_inline_table()
            .is_none_or(|table| !table_has_olem_hook(table, verb))
    });
    Ok(before != handlers.len())
}

fn value_is_empty_array(value: &Value) -> bool {
    value.as_array().is_some_and(|array| array.is_empty())
}

fn item_is_empty_array(item: &Item) -> bool {
    item.as_array_of_tables().is_some_and(|array| array.is_empty())
        || item.as_array().is_some_and(|array| array.is_empty())
}

fn remove_olem_hook_groups(item: &mut Item, event: &str, verb: &str) -> Result<bool> {
    if let Some(groups) = item.as_array_of_tables_mut() {
        let mut changed = false;
        let mut remove = Vec::new();
        for (index, group) in groups.iter_mut().enumerate() {
            let handlers = group
                .get_mut("hooks")
                .with_context(|| format!("hooks.{event} 缺少 hooks 数组"))?;
            let group_changed = remove_olem_handler_array(handlers, event, verb)?;
            if group_changed {
                changed = true;
                if item_is_empty_array(handlers) {
                    remove.push(index);
                }
            }
        }
        for index in remove.into_iter().rev() {
            groups.remove(index);
            changed = true;
        }
        return Ok(changed);
    }
    if let Some(groups) = item.as_array_mut() {
        let mut changed = false;
        let mut remove = Vec::new();
        for (index, value) in groups.iter_mut().enumerate() {
            let group = value
                .as_inline_table_mut()
                .with_context(|| format!("hooks.{event} 的分组必须是 TOML 表"))?;
            let handlers = group
                .get_mut("hooks")
                .with_context(|| format!("hooks.{event} 缺少 hooks 数组"))?;
            let group_changed = remove_olem_handler_value(handlers, event, verb)?;
            if group_changed {
                changed = true;
                if value_is_empty_array(handlers) {
                    remove.push(index);
                }
            }
        }
        for index in remove.into_iter().rev() {
            groups.remove(index);
            changed = true;
        }
        return Ok(changed);
    }
    anyhow::bail!("hooks.{event} 必须是数组")
}

fn remove_olem_hooks_from_document(doc: &mut DocumentMut) -> Result<bool> {
    let Some(hooks) = doc.get_mut("hooks") else {
        return Ok(false);
    };
    let hooks = hooks
        .as_table_like_mut()
        .context("hooks 必须是 TOML 表")?;
    let mut changed = false;
    for (event, _, verb) in HOOKS {
        let Some(groups) = hooks.get_mut(event) else {
            continue;
        };
        let event_changed = remove_olem_hook_groups(groups, event, verb)?;
        if event_changed {
            changed = true;
            if item_is_empty_array(groups) {
                hooks.remove(event);
            }
        }
    }
    Ok(changed)
}

fn remove_olem_namespace(doc: &mut DocumentMut) -> bool {
    let Some(features) = doc
        .get_mut("features")
        .and_then(Item::as_table_like_mut)
    else {
        return false;
    };
    let Some(code_mode) = features
        .get_mut("code_mode")
        .and_then(Item::as_table_like_mut)
    else {
        return false;
    };
    let Some(namespaces) = code_mode
        .get_mut("direct_only_tool_namespaces")
        .and_then(Item::as_array_mut)
    else {
        return false;
    };
    let before = namespaces.len();
    namespaces.retain(|entry| entry.as_str() != Some(NAMESPACE));
    before != namespaces.len()
}

pub(super) fn remove_from_document(doc: &mut DocumentMut) -> Result<bool> {
    let mut changed = false;
    if let Some(item) = doc.get_mut("mcp_servers") {
        let servers = item
            .as_table_like_mut()
            .context("mcp_servers 必须是 TOML 表")?;
        let ids = servers
            .iter()
            .filter(|(_, server)| is_olem_server(server))
            .map(|(id, _)| id.to_owned())
            .collect::<Vec<_>>();
        for id in ids {
            servers.remove(&id);
            changed = true;
        }
    }
    if remove_olem_hooks_from_document(doc)? {
        changed = true;
    }
    changed |= remove_olem_namespace(doc);
    Ok(changed)
}

fn json_handler_has_olem_hook(handler: &serde_json::Value, event: &str) -> bool {
    handler.as_object().is_some_and(|object| {
        ["command", "commandWindows", "command_windows"]
            .into_iter()
            .filter_map(|key| object.get(key).and_then(serde_json::Value::as_str))
            .any(|command| is_olem_hook(command, event))
    })
}

fn remove_olem_hooks_json(
    bytes: &[u8],
    running: Option<&Path>,
) -> Result<Option<Vec<u8>>> {
    let mut document = serde_json::from_slice::<serde_json::Value>(bytes)
        .context("解析 Codex hooks.json 失败")?;
    let root = document
        .as_object_mut()
        .context("Codex hooks.json 顶层必须是 JSON object")?;
    let Some(hooks) = root.get_mut("hooks") else {
        return Ok(None);
    };
    let hooks = hooks
        .as_object_mut()
        .context("Codex hooks.json 的 hooks 必须是 JSON object")?;
    let mut changed = false;
    for (event, _, verb) in HOOKS {
        let Some(groups) = hooks.get_mut(event) else {
            continue;
        };
        let groups = groups
            .as_array_mut()
            .with_context(|| format!("hooks.json 的 {event} 必须是数组"))?;
        let mut ours = running.map(|path| hook_command(path, verb));
        let mut error = None;
        let mut event_changed = false;
        groups.retain_mut(|group| {
            if error.is_some() {
                return true;
            }
            let Some(group) = group.as_object_mut() else {
                error = Some(anyhow::anyhow!("hooks.json 的 {event} 分组必须是对象"));
                return true;
            };
            let has_matcher = group.get("matcher").is_some();
            let Some(handlers) = group.get_mut("hooks").and_then(serde_json::Value::as_array_mut)
            else {
                error = Some(anyhow::anyhow!("hooks.json 的 {event} 缺少 hooks 数组"));
                return true;
            };
            let before = handlers.len();
            handlers.retain(|handler| {
                if error.is_some() {
                    return true;
                }
                if !handler.is_object() {
                    error = Some(anyhow::anyhow!("hooks.json 的 {event} 处理项必须是对象"));
                    return true;
                }
                // 与 has_user_hooks 对齐：仅一次性保留全局 hooks.json 中无 matcher 且完全匹配的托管钩子。
                if !has_matcher
                    && ours
                        .as_ref()
                        .is_some_and(|commands| managed_handler(handler, commands))
                {
                    ours = None;
                    return true;
                }
                !json_handler_has_olem_hook(handler, verb)
            });
            let group_changed = before != handlers.len();
            event_changed |= group_changed;
            changed |= group_changed;
            !(group_changed && handlers.is_empty())
        });
        if let Some(error) = error {
            return Err(error);
        }
        if event_changed && groups.is_empty() {
            hooks.remove(event);
        }
    }
    if !changed {
        return Ok(None);
    }
    if hooks.is_empty() {
        root.remove("hooks");
    }
    let mut rendered = serde_json::to_vec_pretty(&document)?;
    rendered.push(b'\n');
    Ok(Some(rendered))
}

const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

fn regular_config_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
        Ok(meta) => {
            anyhow::ensure!(
                meta.is_file() && !crate::fs_util::is_symlink_or_reparse_point(&meta),
                "配置文件必须是普通文件且不能是符号链接：{}",
                path.display()
            );
            anyhow::ensure!(
                meta.len() <= MAX_CONFIG_BYTES,
                "文件超过 {MAX_CONFIG_BYTES} 字节上限：{}",
                path.display()
            );
            Ok(true)
        }
    }
}

fn read_bounded_regular_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    regular_config_exists(path)?
        .then(|| crate::fs_util::read_bounded(path, MAX_CONFIG_BYTES))
        .transpose()
}

enum WrittenVersion {
    Global(ConfigRevision),
    File(String),
}

pub(super) struct UnmanageBackup {
    path: PathBuf,
    original: Vec<u8>,
    written: WrittenVersion,
}

impl UnmanageBackup {
    // 项目配置和钩子文件不创建锁或备份文件，回滚前核对本次写入的内容。
    fn write_file(path: &Path, original: Vec<u8>, rendered: &[u8]) -> Result<Self> {
        anyhow::ensure!(
            read_bounded_regular_optional(path)?.as_deref() == Some(original.as_slice()),
            "配置文件在取消纳管期间发生变化，请重试：{}",
            path.display()
        );
        crate::fs_util::atomic_write_private(path, rendered)?;
        Ok(Self {
            path: path.to_owned(),
            original,
            written: WrittenVersion::File(crate::fs_util::sha256_hex(rendered)),
        })
    }

    fn restore(&self) -> Result<()> {
        match &self.written {
            WrittenVersion::Global(revision) => {
                anyhow::ensure!(regular_config_exists(&self.path)?, "全局配置已移除");
                ConfigManager::new(&self.path).replace_text(
                    Some(revision),
                    std::str::from_utf8(&self.original)?,
                    "restore external Olem configuration",
                    "codex_config.unmanage_olem",
                )?;
            }
            WrittenVersion::File(digest) => {
                let current =
                    read_bounded_regular_optional(&self.path)?.context("配置文件已移除")?;
                anyhow::ensure!(
                    crate::fs_util::sha256_hex(&current) == *digest,
                    "配置文件已被其他程序修改"
                );
                crate::fs_util::atomic_write_private(&self.path, &self.original)?;
            }
        }
        Ok(())
    }
}

pub(super) fn remove_olem_hooks_file(
    path: &Path,
    running: Option<&Path>,
    backups: &mut Vec<UnmanageBackup>,
) -> Result<bool> {
    let Some(original) = read_bounded_regular_optional(path)? else {
        return Ok(false);
    };
    let Some(rendered) = remove_olem_hooks_json(&original, running)? else {
        return Ok(false);
    };
    backups.push(UnmanageBackup::write_file(path, original, &rendered)?);
    Ok(true)
}

pub(super) fn remove_global_olem_config(
    snapshot: &ConfigSnapshot,
    backups: &mut Vec<UnmanageBackup>,
) -> Result<bool> {
    let path = snapshot.path();
    let mut document = snapshot.document().clone();
    if !remove_from_document(&mut document)? {
        // 即使全局配置无需修改，也不能按已经失效的信任列表修改项目。
        anyhow::ensure!(
            read_bounded_regular_optional(path)?.as_deref()
                == snapshot.exists().then(|| snapshot.raw()),
            "全局配置在取消纳管期间发生变化，请重试"
        );
        return Ok(false);
    }
    anyhow::ensure!(regular_config_exists(path)?, "全局配置已移除，请重试");
    let committed = ConfigManager::new(path).replace_document(
        Some(snapshot.revision()),
        document,
        "remove external Olem configuration",
        "codex_config.unmanage_olem",
    )?;
    backups.push(UnmanageBackup {
        path: path.to_owned(),
        original: snapshot.raw().to_vec(),
        written: WrittenVersion::Global(committed.revision().clone()),
    });
    Ok(true)
}

pub(super) fn remove_project_olem_config(
    path: &Path,
    backups: &mut Vec<UnmanageBackup>,
) -> Result<bool> {
    let Some(original) = read_bounded_regular_optional(path)? else {
        return Ok(false);
    };
    // 受信任项目的 config.toml 直接原子替换，避免在用户仓库留下 .lock/.bak 或改写 .codex 目录权限。
    let text = std::str::from_utf8(&original).context("项目 Codex 配置不是有效 UTF-8")?;
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let mut document = parse_document(body)?;
    if !remove_from_document(&mut document)? {
        return Ok(false);
    }
    let rendered = format!("{bom}{document}");
    backups.push(UnmanageBackup::write_file(
        path,
        original,
        rendered.as_bytes(),
    )?);
    Ok(true)
}

#[derive(Debug, Default)]
pub(crate) struct OlemUnmanageReport {
    pub(crate) config_files: Vec<PathBuf>,
    pub(crate) hooks_files: Vec<PathBuf>,
}

impl OlemUnmanageReport {
    pub(crate) fn changed(&self) -> bool {
        !self.config_files.is_empty() || !self.hooks_files.is_empty()
    }
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

pub(crate) fn unmanage_olem(home: &Path) -> Result<OlemUnmanageReport> {
    let marker = lease_marker_path();
    unmanage_olem_at(home, &marker)
}

pub(crate) fn unmanage_olem_at(home: &Path, marker: &Path) -> Result<OlemUnmanageReport> {
    unmanage_olem_locked(home, marker)
}

fn running_olem_command(home: &Path, marker: &Path) -> Result<Option<PathBuf>> {
    let Some(bytes) = read_optional(marker)? else {
        return Ok(None);
    };
    let state = serde_json::from_slice::<RuntimeConfigLease>(&bytes)
        .context("解析 Codey 运行配置记录失败")?;
    if state.runtime_hooks_applied && state.runtime_home == home {
        Ok(state.olem_command)
    } else {
        Ok(None)
    }
}

fn validate_project_olem_config(path: &Path) -> Result<()> {
    let Some(bytes) = read_bounded_regular_optional(path)? else {
        return Ok(());
    };
    let text = std::str::from_utf8(&bytes).context("项目 Codex 配置不是有效 UTF-8")?;
    let mut document = parse_document(text.trim_start_matches('\u{feff}'))?;
    let _ = remove_from_document(&mut document)?;
    Ok(())
}

fn validate_olem_hooks_file(path: &Path, running: Option<&Path>) -> Result<()> {
    if let Some(bytes) = read_bounded_regular_optional(path)? {
        let _ = remove_olem_hooks_json(&bytes, running)?;
    }
    Ok(())
}

pub(super) fn restore_unmanage_backups(backups: Vec<UnmanageBackup>) -> Vec<String> {
    let mut failed = Vec::new();
    for backup in backups.into_iter().rev() {
        if let Err(error) = backup.restore() {
            failed.push(format!("{}（{error:#}）", backup.path.display()));
        }
    }
    failed
}

fn changed_paths(report: &OlemUnmanageReport) -> String {
    let paths = report
        .config_files
        .iter()
        .chain(report.hooks_files.iter())
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    if paths.is_empty() {
        "无".to_string()
    } else {
        paths.join("、")
    }
}

fn unmanage_olem_locked(home: &Path, marker: &Path) -> Result<OlemUnmanageReport> {
    anyhow::ensure!(home.is_absolute(), "Codex 配置目录必须是绝对路径");
    let _runtime_config_lock = RuntimeConfigLock::acquire(marker)?;
    let running = running_olem_command(home, marker)?;
    let config_path = home.join("config.toml");
    regular_config_exists(&config_path)?;
    let snapshot = ConfigManager::new(&config_path).reload()?;
    let project_roots = project_trust(snapshot.document())
        .filter_map(|(root, trusted)| trusted.then_some(root.to_owned()))
        .collect::<Vec<_>>();
    let global_hooks = home.join("hooks.json");
    let mut project_configs = Vec::new();
    let mut hooks_paths = vec![global_hooks.clone()];

    for project in project_roots {
        let directory = project.join(".codex");
        let metadata = match fs::symlink_metadata(&directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        if crate::fs_util::same_managed_dir(&directory, home) {
            continue;
        }
        anyhow::ensure!(
            metadata.is_dir() && !crate::fs_util::is_symlink_or_reparse_point(&metadata),
            "无法确认项目的 .codex 目录：{}",
            directory.display()
        );
        push_unique(&mut project_configs, directory.join("config.toml"));
        push_unique(&mut hooks_paths, directory.join("hooks.json"));
    }

    // 在首次写入前检查项目配置和钩子，避免因文件损坏而只修改了全局配置。
    for path in &project_configs {
        validate_project_olem_config(path)?;
    }
    for path in &hooks_paths {
        let scoped_running = (path == &global_hooks)
            .then_some(running.as_deref())
            .flatten();
        validate_olem_hooks_file(path, scoped_running)?;
    }

    let mut report = OlemUnmanageReport::default();
    let mut backups = Vec::new();
    if remove_global_olem_config(&snapshot, &mut backups)? {
        report.config_files.push(config_path);
    }
    let result = (|| -> Result<()> {
        for path in project_configs {
            if remove_project_olem_config(&path, &mut backups)? {
                report.config_files.push(path);
            }
        }
        for path in hooks_paths {
            let scoped_running = (path == global_hooks)
                .then_some(running.as_deref())
                .flatten();
            if remove_olem_hooks_file(&path, scoped_running, &mut backups)? {
                report.hooks_files.push(path);
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let failed = restore_unmanage_backups(backups);
        let detail = if failed.is_empty() {
            format!("已回滚先前的修改：{}", changed_paths(&report))
        } else {
            format!("部分文件未能回滚：{}", failed.join("、"))
        };
        return Err(error.context(format!("取消外部 Olem 失败，{detail}")));
    }
    Ok(report)
}

pub(super) fn register(doc: &mut DocumentMut, command: &Path) -> Result<()> {
    let servers = ensure_root_table(doc, "mcp_servers")?;
    let mut server = Table::new();
    server["command"] = value(command.to_string_lossy().as_ref());
    server["args"] = value(Array::from_iter(crate::olem_manager::MCP_ARGS));
    server["startup_timeout_sec"] = value(120);
    server["tool_timeout_sec"] = value(300);
    servers.insert("olem", Item::Table(server));

    // 让 Codex 的工具钩子看到真实工具名和参数，不能把整段代码执行当成读取。
    let features = ensure_root_table(doc, "features")?;
    if let Some(enabled) = features.get("code_mode").and_then(Item::as_bool) {
        let mut mode = Table::new();
        mode["enabled"] = value(enabled);
        features["code_mode"] = Item::Table(mode);
    }
    let mode = ensure_child_table(features, "code_mode")?;
    if !mode.contains_key("direct_only_tool_namespaces") {
        mode["direct_only_tool_namespaces"] = value(Array::new());
    }
    let namespaces = mode["direct_only_tool_namespaces"]
        .as_array_mut()
        .context("features.code_mode.direct_only_tool_namespaces 必须是数组")?;
    let mut present = false;
    namespaces.retain(|entry| {
        entry.as_str() != Some(NAMESPACE) || !std::mem::replace(&mut present, true)
    });
    if !present {
        namespaces.push(NAMESPACE);
    }
    Ok(())
}
