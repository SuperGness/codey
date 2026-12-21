use super::*;
use crate::subagent_gate::{HookCommands, hook_commands_for_executable};

pub(super) const NAMESPACE: &str = "mcp__olem";
const BINARY: &str = if cfg!(windows) { "olem.exe" } else { "olem" };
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<&'static str>,
}

impl OlemStatus {
    pub(crate) fn can_enable(&self) -> bool {
        self.available && self.configuration_allows_registration()
    }

    pub(super) fn configuration_allows_registration(&self) -> bool {
        !self.user_configured && !self.detection_failed
    }
}

pub(super) fn binary_path() -> Result<PathBuf> {
    Ok(std::env::current_exe()
        .context("定位 Codey 内置 Olem 失败")?
        .with_file_name(BINARY))
}

pub(super) fn available(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}

pub(crate) fn olem_status(home: &Path) -> Result<OlemStatus> {
    status_at(home, &binary_path()?, &lease_marker_path())
}

pub(super) fn status_at(home: &Path, binary: &Path, marker: &Path) -> Result<OlemStatus> {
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
    let available = available(binary);
    Ok(OlemStatus {
        available,
        version: option_env!("CODEY_OLEM_VERSION").filter(|_| available),
        ..configuration_status(
            home,
            snapshot.document(),
            hooks.as_deref(),
            running.as_deref(),
        )?
    })
}

fn inspect_config(
    doc: &DocumentMut,
    hooks: Option<&[u8]>,
    running: Option<&Path>,
) -> Result<OlemStatus> {
    let server = configured_server(doc)?;
    Ok(OlemStatus {
        user_configured: server.is_some() || has_user_hooks(doc, hooks, running)?,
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

fn inspect_project(home: &Path, root: &Path) -> Result<OlemStatus> {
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

// 同名服务会占用注册位置，但不一定是已启用的 Olem。
pub(super) fn configured_server(doc: &DocumentMut) -> Result<Option<(&str, bool)>> {
    let Some(servers) = doc.get("mcp_servers") else {
        return Ok(None);
    };
    let servers = servers
        .as_table_like()
        .context("mcp_servers 必须是 TOML 表")?;
    let mut conflict = None;
    for (id, server) in servers.iter() {
        let args = server
            .get("args")
            .and_then(Item::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str);
        let recognized = server
            .get("command")
            .and_then(Item::as_str)
            .is_some_and(|command| {
                matches_command(
                    &std::iter::once(command).chain(args).collect::<Vec<_>>(),
                    None,
                )
            });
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

pub(super) fn register(doc: &mut DocumentMut, command: &Path) -> Result<()> {
    let servers = ensure_root_table(doc, "mcp_servers")?;
    let mut server = Table::new();
    server["command"] = value(command.to_string_lossy().as_ref());
    server["args"] = value(Array::from_iter([
        "mcp", "--global", "--host", "codex", "--mode", "full",
    ]));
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
