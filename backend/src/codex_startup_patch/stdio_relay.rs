//! Codex CLI app-server 的标准输入/输出流中继与设置追踪模块。

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use crate::codex_config_guidance::CODEY_OLEM_GUIDANCE;
use anyhow::{Context, Result};
use memchr::{memchr, memmem};

/// 预测前的会话设置回复不含历史轮次，远小于此上限。
#[cfg(any(windows, target_os = "macos", test))]
pub(super) const PREDICTION_RESUME_LINE_LIMIT: usize = 256 * 1024;

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn wait_for_cli_child_exit(
    child: &mut std::process::Child,
    timeout: Duration,
) -> std::io::Result<bool> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Ok(false);
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn terminate_cli_child(child: &mut std::process::Child, role: &str) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let termination = child.kill();
    // Windows 的终止请求是异步的；回收同样有时限，避免清理失败阻塞包装器退出。
    match wait_for_cli_child_exit(child, Duration::from_secs(1)) {
        Ok(true) => {}
        result => eprintln!(
            "Codey 回收 {role} 失败（PID {}）：终止结果 {termination:?}，等待结果 {result:?}",
            child.id()
        ),
    }
}

#[cfg(test)]
pub(super) fn finish_cli_wrapper_helpers(
    input_router: &mut Option<std::process::Child>,
    output_observer: &mut Option<std::process::Child>,
    drain_timeout: Duration,
) {
    // CLI 已结束，不再需要输入；先清理，避免输出管道未关闭时连带保留输入进程。
    if let Some(relay) = input_router {
        terminate_cli_child(relay, "输入转发器");
    }
    if let Some(observer) = output_observer {
        // 保留末尾通知的排空时间，但后代继承 stdout 时不能无限等待 EOF。
        if !matches!(wait_for_cli_child_exit(observer, drain_timeout), Ok(true)) {
            terminate_cli_child(observer, "输出观察器");
        }
    }
}

/// 在单进程工作线程与匿名管道中继 stdio（Windows 主进程或 macOS 单辅助进程共用）。
#[cfg(any(windows, target_os = "macos", test))]
pub(super) struct InProcessStdioRelays {
    output_done: Option<std::sync::mpsc::Receiver<()>>,
    #[cfg(any(target_os = "macos", test))]
    input_done: Option<std::sync::mpsc::Receiver<()>>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl InProcessStdioRelays {
    #[cfg(windows)]
    pub(super) fn start(
        command: &mut std::process::Command,
        relay_input: bool,
        observe_output: bool,
        runtime_overrides: Vec<String>,
        misc_model: Option<String>,
    ) -> Result<Self> {
        let codex_home = crate::codex_config::codex_home().to_path_buf();
        let mut child_stdin = None;
        let mut input_thread_pipe = None;
        if relay_input {
            let (reader, writer) = std::io::pipe().context("创建 Codex 请求转发管道失败")?;
            child_stdin = Some(reader);
            input_thread_pipe = Some(writer);
        }
        let mut child_stdout = None;
        let mut output_thread_pipe = None;
        if observe_output {
            let (reader, writer) = std::io::pipe().context("创建 Codex 会话响应观察管道失败")?;
            output_thread_pipe = Some(reader);
            child_stdout = Some(writer);
        }

        let relays = Self::spawn_with_streams(
            input_thread_pipe.map(|writer| {
                let input: Box<dyn std::io::BufRead + Send> =
                    Box::new(std::io::BufReader::new(std::io::stdin()));
                let output: Box<dyn std::io::Write + Send> = Box::new(writer);
                (input, output)
            }),
            output_thread_pipe.map(|reader| {
                let input: Box<dyn std::io::Read + Send> = Box::new(reader);
                let output: Box<dyn std::io::Write + Send> = Box::new(std::io::stdout());
                (input, output)
            }),
            codex_home,
            runtime_overrides,
            misc_model,
        )?;

        if let Some(reader) = child_stdin {
            command.stdin(std::process::Stdio::from(reader));
        }
        if let Some(writer) = child_stdout {
            command.stdout(std::process::Stdio::from(writer));
        }
        Ok(relays)
    }

    pub(super) fn spawn_with_streams(
        input_pair: Option<(
            Box<dyn std::io::BufRead + Send>,
            Box<dyn std::io::Write + Send>,
        )>,
        output_pair: Option<(
            Box<dyn std::io::Read + Send>,
            Box<dyn std::io::Write + Send>,
        )>,
        codex_home: std::path::PathBuf,
        runtime_overrides: Vec<String>,
        misc_model: Option<String>,
    ) -> Result<Self> {
        #[cfg(any(target_os = "macos", test))]
        let mut input_done = None;
        if let Some((input, mut output)) = input_pair {
            let home = codex_home.clone();
            let overrides = runtime_overrides.clone();
            let local_router = super::local_router_runtime_enabled(&overrides);
            #[cfg(any(target_os = "macos", test))]
            let (tx, rx) = std::sync::mpsc::channel();
            #[cfg(any(target_os = "macos", test))]
            {
                input_done = Some(rx);
            }
            std::thread::Builder::new()
                .name("codey-stdin-relay".into())
                .spawn(move || {
                    let result = forward_app_server_input(
                        input,
                        &mut output,
                        &overrides,
                        Some(&home),
                        local_router,
                        misc_model.as_deref(),
                    );
                    if let Err(error) = result
                        && error.kind() != std::io::ErrorKind::BrokenPipe
                    {
                        eprintln!("Codey 转发 Codex 请求失败：{error:#}");
                    }
                    #[cfg(any(target_os = "macos", test))]
                    let _ = tx.send(());
                })
                .context("启动同进程输入转发线程失败")?;
        }

        let mut output_done = None;
        if let Some((input, mut output)) = output_pair {
            let (tx, rx) = std::sync::mpsc::channel();
            output_done = Some(rx);
            std::thread::Builder::new()
                .name("codey-stdout-observer".into())
                .spawn(move || {
                    let result = observe_local_app_server_output(input, &mut output, &codex_home);
                    #[cfg(windows)]
                    crate::desktop_evidence::pipe::observation_gap();
                    if let Err(error) = result
                        && error.kind() != std::io::ErrorKind::BrokenPipe
                    {
                        eprintln!("Codey 观察 Codex 会话响应失败：{error:#}");
                    }
                    let _ = tx.send(());
                })
                .context("启动同进程输出观察线程失败")?;
        }

        Ok(Self {
            output_done,
            #[cfg(any(target_os = "macos", test))]
            input_done,
        })
    }

    #[cfg(any(windows, test))]
    pub(super) fn finish(self, drain_timeout: Duration) {
        if drain_timeout.is_zero() {
            return;
        }
        if let Some(done) = self.output_done {
            let _ = done.recv_timeout(drain_timeout);
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn wait_until_finished(self) {
        if let Some(done) = self.output_done {
            let _ = done.recv();
            if let Some(input_done) = self.input_done {
                let _ = input_done.recv_timeout(Duration::from_millis(50));
            }
        } else if let Some(done) = self.input_done {
            let _ = done.recv();
        }
    }
}

const STDIO_RELAY_BUFFER_SHRINK_CAP: usize = 64 * 1024;

fn clear_and_shrink_line(line: &mut Vec<u8>) {
    line.clear();
    if line.capacity() > STDIO_RELAY_BUFFER_SHRINK_CAP {
        line.shrink_to(STDIO_RELAY_BUFFER_SHRINK_CAP);
    }
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn observe_local_app_server_output(
    mut input: impl std::io::Read,
    mut output: impl std::io::Write,
    home: &Path,
) -> std::io::Result<()> {
    let mut buffer = [0; 8192];
    let mut line = Vec::new();
    let mut oversized = false;
    // 小行等到换行才转发以便改写；超过 256 KiB 暂存上限后立即直通剩余字节。
    let mut streaming = false;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            if !streaming {
                if !line.is_empty() {
                    output.write_all(&line)?;
                    remember_app_server_settings(&line, home);
                }
                output.flush()?;
            }
            return Ok(());
        }
        let mut start = 0;
        let chunk_buf = &buffer[..count];
        while let Some(rel_nl) = memchr(b'\n', &chunk_buf[start..]) {
            let nl = start + rel_nl;
            let segment = &chunk_buf[start..nl];
            if streaming {
                output.write_all(&chunk_buf[start..=nl])?;
            } else if line.len() + segment.len() > PREDICTION_RESUME_LINE_LIMIT {
                #[cfg(windows)]
                crate::desktop_evidence::pipe::observation_gap();
                if !line.is_empty() {
                    output.write_all(&line)?;
                }
                output.write_all(&chunk_buf[start..=nl])?;
            } else {
                line.extend_from_slice(segment);
                #[cfg(windows)]
                crate::desktop_evidence::pipe::observe(&line, false);
                remember_app_server_settings(&line, home);
                match rewrite_prediction_resume_response(&line) {
                    Some(rewritten) => output.write_all(&rewritten)?,
                    None => output.write_all(&line)?,
                }
                output.write_all(b"\n")?;
            }
            start = nl + 1;
            clear_and_shrink_line(&mut line);
            oversized = false;
            streaming = false;
        }
        if start < count {
            let tail = &chunk_buf[start..];
            if streaming || oversized {
                output.write_all(tail)?;
            } else if line.len() + tail.len() > PREDICTION_RESUME_LINE_LIMIT {
                #[cfg(windows)]
                crate::desktop_evidence::pipe::observation_gap();
                if !line.is_empty() {
                    output.write_all(&line)?;
                    line.clear();
                }
                output.write_all(tail)?;
                oversized = true;
                streaming = true;
            } else {
                line.extend_from_slice(tail);
            }
        }
        output.flush()?;
    }
}

/// Codex 主进程只为 openai provider 的会话生成输入框预测，预测前会读取会话设置。
/// 主进程与页面的请求均使用 `thread/resume:<uuid>`，不能据此区分来源。
/// 官方账号线路兼容预测时改报 openai；预测与常规对话的 thread/fork、turn/start 仍由
/// stdio 转发层按模型别名路由到本地路由。
#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn rewrite_prediction_resume_response(line: &[u8]) -> Option<Vec<u8>> {
    const RESUME_ID_PREFIX: &str = "thread/resume:";
    memmem::find(line, b"\"thread/resume:")?;
    let mut message = serde_json::from_slice::<serde_json::Value>(line).ok()?;
    if !message.get("id")?.as_str()?.starts_with(RESUME_ID_PREFIX) {
        return None;
    }
    let result = message.get_mut("result")?.as_object_mut()?;
    let official = crate::local_router::is_router_provider(result.get("modelProvider")?.as_str()?)
        && crate::model_id::parse_alias(result.get("model")?.as_str()?)
            .is_some_and(|alias| crate::config::is_official_profile_id(alias.provider_key));
    if !official {
        return None;
    }
    result.insert("modelProvider".into(), "openai".into());
    serde_json::to_vec(&message).ok()
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn remember_app_server_settings(line: &[u8], home: &Path) {
    if memmem::find(line, b"thread/settings/updated").is_none() {
        return;
    }
    let Ok(message) = serde_json::from_slice::<serde_json::Value>(line) else {
        return;
    };
    if message.get("method").and_then(serde_json::Value::as_str) != Some("thread/settings/updated")
        || message.get("id").is_some()
    {
        return;
    }
    let Some(thread_id) = message
        .pointer("/params/threadId")
        .and_then(serde_json::Value::as_str)
    else {
        return;
    };
    let Some(model) = message
        .pointer("/params/threadSettings/model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|model| !model.is_empty())
    else {
        return;
    };
    let provider = message
        .pointer("/params/threadSettings/modelProvider")
        .and_then(serde_json::Value::as_str);
    let selected_at_ms = message
        .get("emittedAtMs")
        .and_then(serde_json::Value::as_i64);
    let effort = message
        .pointer("/params/threadSettings/effort")
        .or_else(|| {
            message.pointer("/params/threadSettings/collaborationMode/settings/reasoning_effort")
        });
    if let Err(error) = crate::session_model::remember_settings(
        home,
        thread_id,
        model,
        provider,
        selected_at_ms,
        effort,
    ) {
        eprintln!("Codey 保存会话模型失败：{error:#}");
    }
}

#[cfg(any(windows, target_os = "macos", test))]
#[derive(serde::Deserialize)]
struct TrackedInputEnvelope<'a> {
    #[serde(borrow, default)]
    method: Option<Cow<'a, str>>,
    #[serde(borrow, default)]
    params: Option<TrackedInputParams<'a>>,
}

#[cfg(any(windows, target_os = "macos", test))]
#[derive(serde::Deserialize)]
struct TrackedInputParams<'a> {
    #[serde(borrow, default, rename = "threadId")]
    thread_id: Option<Cow<'a, str>>,
}

#[cfg(any(windows, target_os = "macos", test))]
fn effective_misc_model<'a>(fallback: Option<&'a str>) -> Option<Cow<'a, str>> {
    if let Some(path) =
        std::env::var_os(super::CLI_WRAPPER_MISC_MODEL_FILE_ENV).filter(|value| !value.is_empty())
        && let Ok(bytes) = crate::fs_util::read_bounded(Path::new(&path), 1024)
    {
        let trimmed = String::from_utf8_lossy(&bytes).trim().to_string();
        return (!trimmed.is_empty()).then_some(Cow::Owned(trimmed));
    }
    fallback
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(Cow::Borrowed)
}

#[cfg(any(windows, target_os = "macos", test))]
fn effective_model_catalog_pointer(
    overrides: &[String],
    pointer_file: Option<&Path>,
) -> super::RuntimeModelCatalogPointer {
    let fallback_path = || {
        super::runtime_override_string(overrides, "model_catalog_json")
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    if let Some(path) = pointer_file
        && let Ok(bytes) = crate::fs_util::read_bounded(path, 4096)
        && let Ok(mut pointer) = serde_json::from_slice::<super::RuntimeModelCatalogPointer>(&bytes)
    {
        pointer.path = pointer
            .path
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(fallback_path);
        return pointer;
    }
    super::RuntimeModelCatalogPointer {
        path: fallback_path(),
        hot_reloaded: false,
        ..Default::default()
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn toml_value_to_json(value: &toml_edit::Value) -> Option<serde_json::Value> {
    match value {
        toml_edit::Value::String(s) => Some(serde_json::Value::String(s.value().clone())),
        toml_edit::Value::Integer(i) => Some(serde_json::Value::from(*i.value())),
        toml_edit::Value::Float(f) => {
            serde_json::Number::from_f64(*f.value()).map(serde_json::Value::Number)
        }
        toml_edit::Value::Boolean(b) => Some(serde_json::Value::Bool(*b.value())),
        toml_edit::Value::Datetime(d) => Some(serde_json::Value::String(d.value().to_string())),
        toml_edit::Value::Array(array) => Some(serde_json::Value::Array(
            array.iter().filter_map(toml_value_to_json).collect(),
        )),
        toml_edit::Value::InlineTable(table) => Some(serde_json::Value::Object(
            table
                .iter()
                .filter_map(|(key, item)| {
                    toml_value_to_json(item).map(|value| (key.to_owned(), value))
                })
                .collect(),
        )),
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn toml_item_to_json(item: &toml_edit::Item) -> Option<serde_json::Value> {
    match item {
        toml_edit::Item::None => None,
        toml_edit::Item::Value(value) => toml_value_to_json(value),
        toml_edit::Item::Table(table) => Some(serde_json::Value::Object(
            table
                .iter()
                .filter_map(|(key, value)| {
                    toml_item_to_json(value).map(|value| (key.to_owned(), value))
                })
                .collect(),
        )),
        toml_edit::Item::ArrayOfTables(tables) => Some(serde_json::Value::Array(
            tables
                .iter()
                .filter_map(|table| toml_item_to_json(&toml_edit::Item::Table(table.clone())))
                .collect(),
        )),
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn merge_json_value(target: &mut serde_json::Value, source: serde_json::Value) {
    match (target, source) {
        (serde_json::Value::Object(target_map), serde_json::Value::Object(source_map)) => {
            for (key, value) in source_map {
                match target_map.get_mut(&key) {
                    Some(existing) if existing.is_object() && value.is_object() => {
                        merge_json_value(existing, value);
                    }
                    _ => {
                        target_map.insert(key, value);
                    }
                }
            }
        }
        (target, source) => {
            *target = source;
        }
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn router_providers_from_runtime_overrides(
    runtime_overrides: &[String],
) -> serde_json::Map<String, serde_json::Value> {
    let router_prefix = format!(
        "model_providers.{}.",
        crate::local_router::ROUTER_PROVIDER_ID
    );
    let legacy_prefix = format!(
        "model_providers.{}.",
        crate::local_router::REMOTE_COMPACTION_PROVIDER_ID
    );
    let mut merged = serde_json::Value::Object(serde_json::Map::new());
    for entry in runtime_overrides {
        let trimmed = entry.trim();
        if !trimmed.starts_with(&router_prefix) && !trimmed.starts_with(&legacy_prefix) {
            continue;
        }
        let Ok(document) = trimmed.parse::<toml_edit::DocumentMut>() else {
            continue;
        };
        let Some(providers) = document.get("model_providers").and_then(toml_item_to_json) else {
            continue;
        };
        merge_json_value(&mut merged, providers);
    }
    let Some(mut map) = merged.as_object().cloned() else {
        return serde_json::Map::new();
    };
    // CLI 隔离模式下仅注入完整 Provider 表（含 name 与 base_url），避免覆盖层缺省字段导致加载失败。
    map.retain(|_, value| {
        value.as_object().is_some_and(|provider| {
            provider
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| !name.trim().is_empty())
                && provider
                    .get("base_url")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|url| !url.trim().is_empty())
        })
    });
    map
}

#[cfg(any(windows, target_os = "macos", test))]
fn inject_runtime_provider_overrides(
    params: &mut serde_json::Map<String, serde_json::Value>,
    base_router_providers: &serde_json::Map<String, serde_json::Value>,
    supports_websockets: Option<bool>,
    stream_max_retries: Option<u32>,
) {
    use serde_json::Value;

    if (supports_websockets.is_none() && stream_max_retries.is_none())
        || base_router_providers.is_empty()
    {
        return;
    }
    let mut providers = base_router_providers.clone();
    for provider in providers.values_mut() {
        let Some(object) = provider.as_object_mut() else {
            continue;
        };
        if let Some(enabled) = supports_websockets {
            object.insert("supports_websockets".into(), Value::Bool(enabled));
        }
        if let Some(retries) = stream_max_retries {
            object.insert("stream_max_retries".into(), Value::from(retries));
        }
    }
    if !params.get("config").is_some_and(Value::is_object) {
        params.insert("config".into(), serde_json::json!({}));
    }
    if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
        config.insert("model_providers".into(), Value::Object(providers));
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn inject_runtime_model_catalog(
    params: &mut serde_json::Map<String, serde_json::Value>,
    catalog_path: &str,
    overwrite: bool,
) {
    use serde_json::Value;

    if !overwrite {
        let already_set = params
            .get("config")
            .and_then(Value::as_object)
            .and_then(|config| config.get("model_catalog_json"))
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty());
        if already_set {
            return;
        }
    }
    if !params.get("config").is_some_and(Value::is_object) {
        params.insert("config".into(), serde_json::json!({}));
    }
    if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
        config.insert(
            "model_catalog_json".into(),
            Value::String(catalog_path.to_owned()),
        );
    }
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn forward_app_server_input(
    input: impl std::io::BufRead,
    output: impl std::io::Write,
    runtime_overrides: &[String],
    codex_home: Option<&Path>,
    local_router_enabled: bool,
    misc_model: Option<&str>,
) -> std::io::Result<()> {
    let catalog_pointer_file = std::env::var_os(super::CLI_WRAPPER_MODEL_CATALOG_FILE_ENV)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    forward_app_server_input_with_catalog_file(
        input,
        output,
        runtime_overrides,
        codex_home,
        local_router_enabled,
        misc_model,
        catalog_pointer_file.as_deref(),
    )
}

#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn forward_app_server_input_with_catalog_file(
    mut input: impl std::io::BufRead,
    mut output: impl std::io::Write,
    runtime_overrides: &[String],
    codex_home: Option<&Path>,
    local_router_enabled: bool,
    misc_model: Option<&str>,
    catalog_pointer_file: Option<&Path>,
) -> std::io::Result<()> {
    let mut line = Vec::new();
    let mut live_threads = HashSet::<String>::new();
    let base_router_providers = router_providers_from_runtime_overrides(runtime_overrides);
    let native_resume_url = std::env::var(super::CLI_WRAPPER_NATIVE_RESUME_URL_ENV).ok();
    if local_router_enabled
        && let Some(url) = native_resume_url.as_deref()
        && !reqwest::Url::parse(url).is_ok_and(|url| {
            url.scheme() == "http" && url.host_str() == Some("127.0.0.1") && url.port().is_some()
        })
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Codey 原生会话恢复地址必须指向本机路由",
        ));
    }
    let needs_olem_guidance =
        super::runtime_override_string(runtime_overrides, "mcp_servers.olem.command")
            .is_some_and(|command| !command.trim().is_empty())
            && !super::runtime_override_string(
                runtime_overrides,
                "features.multi_agent_v2.root_agent_usage_hint_text",
            )
            .is_some_and(|hint| hint.contains(CODEY_OLEM_GUIDANCE));
    loop {
        clear_and_shrink_line(&mut line);
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        // 大部分高频请求（如流式增量与工具确认）既不改写也不影响活跃会话索引，跳过 JSON 解析。
        let may_track_or_rewrite = memmem::find(&line, b"\"thread/").is_some()
            || memmem::find(&line, b"\"turn/start\"").is_some()
            || memmem::find(&line, b":codey:").is_some();
        if !may_track_or_rewrite {
            output.write_all(&line)?;
            output.flush()?;
            continue;
        }
        let mut rewritten_message = None;
        if let Ok(envelope) = serde_json::from_slice::<TrackedInputEnvelope<'_>>(&line)
            && let Some(method_name) = envelope.method.as_deref()
        {
            match method_name {
                "thread/unsubscribe" | "thread/archive" => {
                    if let Some(thread_id) = envelope
                        .params
                        .as_ref()
                        .and_then(|params| params.thread_id.as_deref())
                    {
                        live_threads.remove(thread_id);
                    }
                }
                "thread/settings/update" | "turn/start" => {
                    if let Some(thread_id) = envelope
                        .params
                        .as_ref()
                        .and_then(|params| params.thread_id.as_deref())
                        && !live_threads.contains(thread_id)
                    {
                        // 活跃会话的选择保留在原生进程内，磁盘上的最后一轮可能更旧。
                        live_threads.insert(thread_id.to_owned());
                    }
                }
                "thread/start" | "thread/resume" | "thread/fork" => {
                    if let Ok(mut message) = serde_json::from_slice::<serde_json::Value>(&line) {
                        let resolved_misc_model =
                            matches!(method_name, "thread/start" | "thread/fork")
                                .then(|| effective_misc_model(misc_model))
                                .flatten();
                        let mut changed = rewrite_title_generation_request(
                            &mut message,
                            runtime_overrides,
                            resolved_misc_model.as_deref(),
                        );
                        if needs_olem_guidance {
                            changed |= preserve_olem_guidance(&mut message);
                        }
                        if local_router_enabled {
                            if message.get("params").is_none_or(serde_json::Value::is_null) {
                                message["params"] = serde_json::json!({});
                            }
                            if let Some(params) = message
                                .get_mut("params")
                                .and_then(serde_json::Value::as_object_mut)
                            {
                                let force_catalog_refresh = params
                                    .remove("codeyRefreshModelCatalog")
                                    .and_then(|value| value.as_bool())
                                    == Some(true);
                                let catalog_pointer = effective_model_catalog_pointer(
                                    runtime_overrides,
                                    catalog_pointer_file,
                                );
                                params.remove("model_provider");
                                if let Some(config) = params
                                    .get_mut("config")
                                    .and_then(serde_json::Value::as_object_mut)
                                {
                                    config.retain(|key, _| {
                                        key != "model_provider"
                                            && !key.starts_with("model_provider.")
                                            && key != "model_providers"
                                            && !key.starts_with("model_providers.")
                                    });
                                }
                                if method_name == "thread/resume" {
                                    let thread_id_for_cold = params
                                        .get("threadId")
                                        .and_then(serde_json::Value::as_str)
                                        .unwrap_or_default()
                                        .to_owned();
                                    let was_cold = !thread_id_for_cold.is_empty()
                                        && !live_threads.contains(&thread_id_for_cold);
                                    let is_routed_resume = rewrite_resume_params(
                                        params,
                                        runtime_overrides,
                                        codex_home,
                                        &mut live_threads,
                                        force_catalog_refresh,
                                        catalog_pointer.path.as_deref(),
                                        native_resume_url.as_deref(),
                                    );
                                    if (force_catalog_refresh
                                        || (catalog_pointer.hot_reloaded
                                            && was_cold
                                            && is_routed_resume))
                                        && let Some(catalog_path) = catalog_pointer.path.as_deref()
                                    {
                                        inject_runtime_model_catalog(params, catalog_path, true);
                                    }
                                    if is_routed_resume
                                        && (force_catalog_refresh
                                            || (was_cold
                                                && catalog_pointer.has_runtime_overrides()))
                                    {
                                        inject_runtime_provider_overrides(
                                            params,
                                            &base_router_providers,
                                            catalog_pointer.supports_websockets,
                                            catalog_pointer.stream_max_retries,
                                        );
                                    }
                                } else {
                                    params.insert(
                                        "modelProvider".into(),
                                        crate::local_router::ROUTER_PROVIDER_ID.into(),
                                    );
                                    if (force_catalog_refresh || catalog_pointer.hot_reloaded)
                                        && let Some(catalog_path) = catalog_pointer.path.as_deref()
                                    {
                                        inject_runtime_model_catalog(params, catalog_path, true);
                                    }
                                    inject_runtime_provider_overrides(
                                        params,
                                        &base_router_providers,
                                        catalog_pointer.supports_websockets,
                                        catalog_pointer.stream_max_retries,
                                    );
                                }
                                changed = true;
                            }
                        }
                        if changed {
                            rewritten_message = Some(message);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(message) = rewritten_message {
            line = serde_json::to_vec(&message).map_err(std::io::Error::other)?;
            line.push(b'\n');
        }
        #[cfg(windows)]
        if line.len() > PREDICTION_RESUME_LINE_LIMIT {
            crate::desktop_evidence::pipe::observation_gap();
        } else {
            crate::desktop_evidence::pipe::observe(&line, true);
        }
        output.write_all(&line)?;
        output.flush()?;
    }
}

#[cfg(test)]
pub(super) fn route_local_app_server_input(
    input: impl std::io::BufRead,
    output: impl std::io::Write,
    runtime_overrides: &[String],
    codex_home: Option<&Path>,
) -> std::io::Result<()> {
    forward_app_server_input(input, output, runtime_overrides, codex_home, true, None)
}

// Desktop 的会话指令会覆盖启动参数。只补充内置工具的说明，保留原指令和会话级服务选择。
fn preserve_olem_guidance(message: &mut serde_json::Value) -> bool {
    let Some(params) = message.get_mut("params") else {
        return false;
    };
    if params["ephemeral"] == true
        || params["threadSource"] == "thread_title"
        || params["config"]["mcp_servers"].get("olem").is_some()
        || params["config"].as_object().is_some_and(|config| {
            config
                .keys()
                .any(|key| key == "mcp_servers.olem" || key.starts_with("mcp_servers.olem."))
        })
    {
        return false;
    }
    let instructions = if params["developerInstructions"].is_string() {
        params.get_mut("developerInstructions")
    } else {
        params.pointer_mut("/config/developer_instructions")
    };
    let Some(serde_json::Value::String(text)) = instructions else {
        return false;
    };
    if text.contains(CODEY_OLEM_GUIDANCE) {
        return false;
    }
    if !text.is_empty() && !text.ends_with("\n\n") {
        text.push_str(if text.ends_with('\n') { "\n" } else { "\n\n" });
    }
    text.push_str(CODEY_OLEM_GUIDANCE);
    true
}

/// Desktop 用来源和临时会话标记识别标题任务，也可能从已有会话分支。
/// 后续标题 turn/start 传 model:null，沿用临时会话的模型。
#[cfg(any(windows, target_os = "macos", test))]
pub(super) fn rewrite_title_generation_request(
    message: &mut serde_json::Value,
    runtime_overrides: &[String],
    misc_model: Option<&str>,
) -> bool {
    if !matches!(
        message.get("method").and_then(serde_json::Value::as_str),
        Some("thread/start" | "thread/fork")
    ) {
        return false;
    }
    let Some(params) = message
        .get_mut("params")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return false;
    };
    if params.get("ephemeral").and_then(serde_json::Value::as_bool) != Some(true)
        || params
            .get("threadSource")
            .and_then(serde_json::Value::as_str)
            != Some("thread_title")
    {
        return false;
    }
    let mut changed = false;
    if let Some(model) = misc_model.map(str::trim).filter(|model| !model.is_empty()) {
        params.insert("model".into(), model.into());
        changed = true;
    }
    // Desktop 用 {enabled:false} 禁用 MCP。CLI 注入的 Olem 传输字段在
    // 此覆盖层缺失时会使配置解析失败；补齐禁用条目的 command，不启动服务。
    if let Some(server) = params
        .get_mut("config")
        .and_then(|config| config.get_mut("mcp_servers"))
        .and_then(|servers| servers.get_mut("olem"))
        .and_then(serde_json::Value::as_object_mut)
        && server.get("enabled").and_then(serde_json::Value::as_bool) == Some(false)
        && !server.contains_key("command")
        && !server.contains_key("url")
        && let Some(command) =
            super::runtime_override_string(runtime_overrides, "mcp_servers.olem.command")
                .filter(|command| !command.trim().is_empty())
    {
        server.insert("command".into(), command.into());
        changed = true;
    }
    changed
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn app_server_input_relay_required(
    overrides: &[String],
    misc_model: Option<&str>,
) -> bool {
    super::local_router_runtime_enabled(overrides)
        || misc_model.is_some_and(|model| !model.trim().is_empty())
        || super::runtime_override_string(overrides, "mcp_servers.olem.command").is_some()
}

#[cfg(any(windows, target_os = "macos", test))]
fn rewrite_resume_params(
    params: &mut serde_json::Map<String, serde_json::Value>,
    overrides: &[String],
    home: Option<&Path>,
    live_threads: &mut HashSet<String>,
    force_catalog_refresh: bool,
    effective_catalog_path: Option<&str>,
    native_resume_url: Option<&str>,
) -> bool {
    use serde_json::Value;

    params.remove("modelProvider");
    let thread_id = params
        .get("threadId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    // 桌面端通常同时传入 ID 和历史文件。Codex 优先加载 history 或非空 path，
    // 只有路径与该 ID 的索引一致，才能沿用这条对话的模型、账号和推理强度。
    let session = home.and_then(|home| {
        if thread_id.is_empty() || params.get("history").is_some_and(|value| !value.is_null()) {
            return None;
        }
        let session = crate::session_model::SessionModelReader::open(home, &thread_id)
            .map_err(|error| eprintln!("Codey 读取会话索引失败：{error:#}"))
            .ok()?;
        if let Some(path) = params.get("path").filter(|value| !value.is_null()) {
            let path = path.as_str()?;
            if !path.is_empty()
                && !session
                    .matches_rollout_path(Path::new(path))
                    .map_err(|error| eprintln!("Codey 核对会话路径失败：{error:#}"))
                    .ok()?
            {
                return None;
            }
        }
        Some(session)
    });
    let provider = session.as_ref().and_then(|session| session.provider());
    // Codex 禁止恢复时更换提供方。仅覆盖本次恢复的内置 OpenAI 地址，
    // 即使 path 或 history 无法确认会话 ID，后续手动选择也不会把线路别名发往官方端点。
    if matches!(provider, Some("openai") | None)
        && let Some(url) = native_resume_url
    {
        let config = params.entry("config").or_insert(Value::Null);
        if config.is_null() || config.is_object() {
            config["openai_base_url"] = url.into();
        }
    }
    let native_routed = provider == Some("openai") && native_resume_url.is_some();
    let routed = native_routed || provider.is_some_and(crate::local_router::is_router_provider);
    // 桌面恢复请求的顶层 model 为 null 时，config 可能只复制了启动默认值。
    // 顶层显式选择（包括用户选回默认模型）和目录热刷新仍优先。
    let launcher_model = (!routed || params.get("model").is_some_and(Value::is_null))
        .then(|| super::runtime_override_string(overrides, "model"))
        .flatten()
        .filter(|model| routed || crate::model_id::parse_alias(model).is_some());
    let is_launcher_model = |value: &Value| {
        value.as_str().is_some_and(|model| {
            launcher_model
                .as_deref()
                .is_some_and(|default| crate::model_id::equal(default, model))
        })
    };
    if params.get("model").is_some_and(|model| {
        !model.is_null()
            && ((!force_catalog_refresh && (provider.is_none() || is_launcher_model(model)))
                || model.as_str().is_some_and(|model| model.trim().is_empty()))
    }) {
        params.remove("model");
    }
    if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut)
        && config.get("model").is_some_and(|model| {
            model.is_null()
                || model.as_str().is_some_and(|value| value.trim().is_empty())
                || (!force_catalog_refresh && (provider.is_none() || is_launcher_model(model)))
        })
    {
        config.remove("model");
    }

    if routed && let Some(path) = effective_catalog_path {
        // 桌面端也会在恢复请求里直接传入未带线路的模型名。
        let selection = if params.get("model").is_some_and(Value::is_string) {
            params.get_mut("model")
        } else {
            params
                .get_mut("config")
                .and_then(|config| config.get_mut("model"))
        };
        if let Some(Value::String(model)) = selection {
            match cached_catalog_models(path) {
                Ok(models) => {
                    let route = session.as_ref().and_then(|s| s.native_route_provider_id());
                    if let Some(slug) =
                        catalog_resume_slug(&models, model, provider, route.as_deref())
                    {
                        *model = slug.to_owned();
                    }
                }
                Err(error) => eprintln!("Codey 读取恢复模型目录失败：{error:#}"),
            }
        }
    }
    let config = params.get("config").and_then(Value::as_object);
    let explicit_model = params.get("model").is_some_and(|value| !value.is_null())
        || config.is_some_and(|config| config.get("model").is_some_and(|value| !value.is_null()));
    let explicit_effort =
        config.is_some_and(|config| config.contains_key("model_reasoning_effort"));
    let cold = !live_threads.contains(&thread_id);
    let restored = match (&session, provider) {
        (Some(session), Some(provider))
            if !explicit_model && cold && (routed || explicit_effort) =>
        {
            read_resume_settings(session, provider, routed, overrides, effective_catalog_path)
                .map_err(|error| eprintln!("Codey 恢复会话模型失败：{error:#}"))
                .ok()
                .flatten()
        }
        _ => None,
    };
    let has_model_override = explicit_model || restored.is_some();
    if let Some((model, effort)) = restored {
        params.insert("model".into(), model.into());
        if let Some(effort) = effort {
            if effort.is_null() {
                if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
                    config.remove("model_reasoning_effort");
                }
            } else if params.get("config").is_none_or(Value::is_null) {
                params.insert(
                    "config".into(),
                    serde_json::json!({"model_reasoning_effort": effort}),
                );
            } else if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
                config.insert("model_reasoning_effort".into(), effort);
            }
        }
    } else if force_catalog_refresh && explicit_model && !explicit_effort && cold && routed {
        let requested_model = params.get("model").and_then(Value::as_str).or_else(|| {
            params
                .get("config")
                .and_then(Value::as_object)
                .and_then(|config| config.get("model"))
                .and_then(Value::as_str)
        });
        if let (Some(session), Some(provider), Some(requested)) =
            (&session, provider, requested_model)
            && let Some((saved_model, Some(saved_effort))) =
                read_resume_settings(session, provider, routed, overrides, effective_catalog_path)
                    .map_err(|error| eprintln!("Codey 恢复会话模型失败：{error:#}"))
                    .ok()
                    .flatten()
            && crate::model_id::equal(requested, &saved_model)
            && !saved_effort.is_null()
        {
            if params.get("config").is_none_or(Value::is_null) {
                params.insert(
                    "config".into(),
                    serde_json::json!({"model_reasoning_effort": saved_effort}),
                );
            } else if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
                config.insert("model_reasoning_effort".into(), saved_effort);
            }
        }
    }
    // 覆盖模型或推理强度会影响 Codex 恢复历史设置，同时传入索引确认的原提供方。
    // 无法确认模型时让 Codex 自行恢复，避免推理强度覆盖连带切换模型和提供方。
    if let Some(provider) = provider
        && has_model_override
    {
        params.insert("modelProvider".into(), provider.into());
        if explicit_model {
            live_threads.insert(thread_id);
        }
    } else if force_catalog_refresh && has_model_override {
        params.insert(
            "modelProvider".into(),
            crate::local_router::ROUTER_PROVIDER_ID.into(),
        );
        if !thread_id.is_empty() {
            live_threads.insert(thread_id);
        }
    } else if let Some(config) = params.get_mut("config").and_then(Value::as_object_mut) {
        config.remove("model_reasoning_effort");
    }
    routed
        || params
            .get("modelProvider")
            .and_then(Value::as_str)
            .is_some_and(crate::local_router::is_router_provider)
}

#[cfg(any(windows, target_os = "macos", test))]
fn read_resume_settings(
    session: &crate::session_model::SessionModelReader<'_>,
    provider: &str,
    routed: bool,
    overrides: &[String],
    effective_catalog_path: Option<&str>,
) -> Result<Option<(String, Option<serde_json::Value>)>> {
    let saved = session.read_model()?;
    if routed {
        let Some((model, catalog_models)) =
            resolve_resume_model_with_entries(&saved, overrides, effective_catalog_path)?
        else {
            return Ok(None);
        };
        let effort = saved.get("reasoningEffort").cloned().filter(|value| {
            value.is_null()
                || value.as_str().is_some_and(|effort| {
                    catalog_supports_reasoning_effort(&catalog_models, &model, effort)
                })
        });
        return Ok(Some((model, effort)));
    }
    // 未接入路由的对话只在请求明确指定推理强度时补齐同一提供方的历史模型。
    if saved["modelProvider"].as_str() != Some(provider) {
        return Ok(None);
    }
    Ok(saved["model"]
        .as_str()
        .map(|model| (model.to_owned(), None)))
}

#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone)]
struct CachedCatalogModel {
    slug: String,
    supported_efforts: Option<Vec<String>>,
}

#[cfg(any(windows, target_os = "macos", test))]
fn catalog_supports_reasoning_effort(
    models: &[CachedCatalogModel],
    slug: &str,
    effort: &str,
) -> bool {
    let effort = effort.trim();
    if effort.is_empty() {
        return false;
    }
    models
        .iter()
        .find(|entry| crate::model_id::equal(&entry.slug, slug))
        .and_then(|entry| entry.supported_efforts.as_deref())
        .is_none_or(|levels| {
            levels
                .iter()
                .any(|level| level.eq_ignore_ascii_case(effort))
        })
}

#[cfg(any(windows, target_os = "macos", test))]
fn cached_catalog_models(catalog_path: &str) -> Result<Vec<CachedCatalogModel>> {
    type CatalogCache = (
        String,
        crate::fs_util::FileFingerprint,
        Vec<CachedCatalogModel>,
    );
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<CatalogCache>>> =
        std::sync::OnceLock::new();
    let metadata = std::fs::metadata(catalog_path)?;
    let sig = crate::fs_util::FileFingerprint::from_metadata(&metadata);
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((cached_path, cached_sig, cached_models)) = guard.as_ref()
        && cached_path == catalog_path
        && *cached_sig == sig
    {
        return Ok(cached_models.clone());
    }
    let bytes = std::fs::read(catalog_path)?;
    let catalog: serde_json::Value = serde_json::from_slice(&bytes)?;
    let models = catalog
        .get("models")
        .and_then(serde_json::Value::as_array)
        .context("模型目录缺少 models")?;
    let parsed = models
        .iter()
        .filter_map(|entry| {
            let slug = entry.get("slug")?.as_str()?.to_owned();
            let supported_efforts = entry
                .get("supported_reasoning_levels")
                .and_then(serde_json::Value::as_array)
                .map(|levels| {
                    levels
                        .iter()
                        .filter_map(|level| {
                            level
                                .as_str()
                                .or_else(|| level.get("effort").and_then(serde_json::Value::as_str))
                                .map(str::trim)
                                .filter(|effort| !effort.is_empty())
                                .map(str::to_owned)
                        })
                        .collect::<Vec<_>>()
                });
            Some(CachedCatalogModel {
                slug,
                supported_efforts,
            })
        })
        .collect::<Vec<_>>();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((catalog_path.to_owned(), sig, parsed.clone()));
    }
    Ok(parsed)
}

#[cfg(test)]
pub(super) fn resolve_resume_model(
    saved: &serde_json::Value,
    overrides: &[String],
) -> Result<Option<String>> {
    resolve_resume_model_with_entries(saved, overrides, None)
        .map(|resolved| resolved.map(|(slug, _)| slug))
}

#[cfg(any(windows, target_os = "macos", test))]
fn resolve_resume_model_with_entries(
    saved: &serde_json::Value,
    overrides: &[String],
    effective_catalog_path: Option<&str>,
) -> Result<Option<(String, Vec<CachedCatalogModel>)>> {
    let Some(model) = saved.get("model").and_then(serde_json::Value::as_str) else {
        return Ok(None);
    };
    let catalog_path = effective_catalog_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .or_else(|| super::runtime_override_string(overrides, "model_catalog_json"));
    let Some(catalog_path) = catalog_path else {
        let trimmed = model.trim();
        if !trimmed.is_empty() && crate::model_id::parse_alias(trimmed).is_none() {
            return Ok(Some((trimmed.to_owned(), Vec::new())));
        }
        return Ok(None);
    };
    let models = cached_catalog_models(&catalog_path)?;
    let provider = saved
        .get("modelProvider")
        .and_then(serde_json::Value::as_str);
    let route = saved
        .get("nativeRouteProviderId")
        .and_then(serde_json::Value::as_str);
    let slug = catalog_resume_slug(&models, model, provider, route).map(str::to_owned);
    Ok(slug.map(|slug| (slug, models)))
}

#[cfg(any(windows, target_os = "macos", test))]
fn catalog_resume_slug<'a>(
    models: &'a [CachedCatalogModel],
    model: &str,
    provider: Option<&str>,
    native_route: Option<&str>,
) -> Option<&'a str> {
    use crate::model_id::{equal, model_alias, parse_alias};
    let exact = |name: &str| {
        models
            .iter()
            .find(|entry| equal(&entry.slug, name))
            .map(|entry| entry.slug.as_str())
    };
    if let Some(slug) = exact(model) {
        return Some(slug);
    }
    if let Some(provider) = provider.map(str::trim).filter(|id| {
        !id.is_empty() && *id != "openai" && !crate::local_router::is_router_provider(id)
    }) {
        return exact(&model_alias(provider, model));
    }
    // 原生会话只记录了模型名时优先沿用创建账号。其余按目录中的官方账号顺序匹配。
    if let Some(route) = native_route
        && let Some(slug) = exact(&model_alias(route, model))
    {
        return Some(slug);
    }
    let mut unique = None;
    let mut ambiguous = false;
    for entry in models {
        let Some(alias) =
            parse_alias(&entry.slug).filter(|alias| equal(alias.upstream_model, model))
        else {
            continue;
        };
        if crate::config::is_official_profile_id(alias.provider_key)
            || alias.provider_key == "openai"
        {
            return Some(&entry.slug);
        }
        ambiguous |= unique.replace(entry.slug.as_str()).is_some();
    }
    unique.filter(|_| !ambiguous)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn native_resume_keeps_openai_and_maps_only_available_models() {
        use serde_json::json;
        let home = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, creator_account_id TEXT);
             INSERT INTO threads VALUES ('native', 'SHARED', 'openai', NULL),
                ('account', 'shared', 'openai', 'other'), ('manual', 'second/shared', 'openai', 'other'),
                ('other', 'shared', 'vendor', NULL), ('old', 'shared', 'codey_router', NULL),
                ('unknown', 'ambiguous', 'openai', NULL);",
        ).unwrap();
        let path = home.path().join("models.json");
        let first = "codey-official-account-first/shared";
        std::fs::write(&path, json!({"models":[
            {"slug":"third/shared"}, {"slug":first}, {"slug":"codey-official-account-other/shared"},
            {"slug":"second/shared"}, {"slug":"a/ambiguous"}, {"slug":"b/ambiguous"}
        ]}).to_string()).unwrap();
        let url = "http://127.0.0.1:1234/v1/native/test";
        let resume = |mut params: serde_json::Value| {
            rewrite_resume_params(
                params.as_object_mut().unwrap(),
                &["model=\"third/shared\"".into()],
                Some(home.path()),
                &mut HashSet::new(),
                false,
                path.to_str(),
                Some(url),
            );
            params
        };
        let native = resume(json!({"threadId":"native", "model":null,
            "config":{"model":"third/shared", "service_tier":"priority"}}));
        let rollout = home.path().join("account.jsonl");
        std::fs::write(
            &rollout,
            r#"{"type":"session_meta","payload":{"id":"account","model_provider":"openai"}}"#,
        )
        .unwrap();
        db.execute_batch(
            "ALTER TABLE threads ADD COLUMN rollout_path TEXT;
            UPDATE threads SET rollout_path='account.jsonl' WHERE id='account';",
        )
        .unwrap();
        let other = home.path().join("other.jsonl");
        std::fs::write(
            &other,
            r#"{"type":"session_meta","payload":{"id":"other"}}"#,
        )
        .unwrap();
        for input in [
            json!({"threadId":"account", "path":other}),
            json!({"threadId":"account", "path":rollout, "history":[]}),
        ] {
            let result = resume(input);
            assert!(result.get("model").is_none());
            assert!(result.get("modelProvider").is_none());
        }
        assert_eq!(native["modelProvider"], "openai");
        assert_eq!(native["model"], first);
        assert_eq!(
            native["config"],
            json!({"openai_base_url":url,"service_tier":"priority"})
        );
        assert_eq!(
            resume(json!({"threadId":"native","model":"shared"}))["model"],
            first
        );
        assert_eq!(
            resume(json!({"threadId":"native","config":{"model":"shared"}}))["config"]["model"],
            first
        );
        assert_eq!(
            resume(json!({"threadId":"native","model":"third/shared"}))["model"],
            "third/shared"
        );
        for params in [
            json!({"threadId":"account", "path":rollout, "history":null}),
            json!({"threadId":"account", "path":""}),
            json!({"threadId":"account","model":"SHARED"}),
        ] {
            assert_eq!(
                resume(params)["model"],
                "codey-official-account-other/shared"
            );
        }
        assert_eq!(
            resume(json!({"threadId":"manual"}))["model"],
            "second/shared"
        );
        assert_eq!(
            resume(json!({"threadId":"other"})),
            json!({"threadId":"other"})
        );
        assert_eq!(
            resume(json!({"threadId":"old"})),
            json!({"threadId":"old","modelProvider":"codey_router","model":first})
        );
        assert_eq!(
            resume(json!({"threadId":"unknown"})),
            json!({"threadId":"unknown","config":{"openai_base_url":url}})
        );
    }

    #[test]
    fn resume_distinguishes_copied_launch_defaults_from_an_explicit_model() {
        use serde_json::json;
        let home = tempfile::tempdir().unwrap();
        rusqlite::Connection::open(home.path().join("state_5.sqlite"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE threads (id TEXT, model_provider TEXT);
                 INSERT INTO threads VALUES ('saved', 'codey_router');",
            )
            .unwrap();
        remember_app_server_settings(
            &serde_json::to_vec(&json!({"method":"thread/settings/updated", "params":{
                "threadId":"saved","threadSettings":{"model":"route/chosen","effort":"high"}
            }}))
            .unwrap(),
            home.path(),
        );
        let catalog = home.path().join("catalog.json");
        std::fs::write(
            &catalog,
            r#"{"models":[{"slug":"route/chosen"},{"slug":"route/default"}]}"#,
        )
        .unwrap();
        let overrides = [
            "model=\"route/default\"".to_string(),
            format!(
                "model_catalog_json={}",
                toml_edit::Value::from(catalog.to_str().unwrap())
            ),
        ];
        let resume = |mut params: serde_json::Value, refresh| {
            params["threadId"] = "saved".into();
            rewrite_resume_params(
                params.as_object_mut().unwrap(),
                &overrides,
                Some(home.path()),
                &mut HashSet::new(),
                refresh,
                None,
                None,
            );
            params
        };
        let copied = json!({"model":null,"config":{"model":"route/default","model_reasoning_effort":"medium","x":1}});
        let restored = resume(copied.clone(), false);
        assert_eq!(restored["model"], "route/chosen");
        assert_eq!(restored["modelProvider"], "codey_router");
        assert_eq!(
            restored["config"],
            json!({"model_reasoning_effort":"high","x":1})
        );
        assert_eq!(resume(copied, true)["config"]["model"], "route/default");
        let explicit = resume(json!({"model":"route/default"}), false);
        assert_eq!(explicit["model"], "route/default");
        let configured = resume(
            json!({"model":null,"config":{"model":"route/other"}}),
            false,
        );
        assert_eq!(configured["config"]["model"], "route/other");
        assert!(configured["model"].is_null());
    }

    #[test]
    fn oversized_output_line_streams_before_one_megabyte_and_preserves_bytes() {
        struct Chunked<'a>(&'a [u8]);
        impl Read for Chunked<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                let take = 4096.min(buffer.len()).min(self.0.len());
                buffer[..take].copy_from_slice(&self.0[..take]);
                self.0 = &self.0[take..];
                Ok(take)
            }
        }
        let home = tempfile::tempdir().unwrap();
        let big = "a".repeat(PREDICTION_RESUME_LINE_LIMIT + 10_000);
        let tail = serde_json::json!({
            "method": "thread/settings/updated",
            "params": { "threadId": "after-big", "threadSettings": { "model": "route/ok" } }
        });
        let input = format!("{big}\n{tail}\n");
        let mut output = Vec::new();
        observe_local_app_server_output(Chunked(input.as_bytes()), &mut output, home.path())
            .unwrap();
        assert_eq!(output, input.as_bytes());
        assert_eq!(
            crate::session_model::read(home.path(), "after-big").unwrap()["model"],
            "route/ok"
        );
    }

    #[test]
    fn unrelated_input_lines_bypass_json_parsing_and_turn_start_tracks_live_thread() {
        let home = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('t1', 'route/saved', 'codey_router', 't1.jsonl');",
        )
        .unwrap();
        std::fs::write(
            home.path().join("t1.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"t1","model_provider":"codey_router"}}),
                serde_json::json!({"type":"turn_context","payload":{"model":"route/saved"}})
            ),
        )
        .unwrap();
        let catalog = home.path().join("catalog.json");
        std::fs::write(&catalog, r#"{"models":[{"slug":"route/saved"}]}"#).unwrap();
        let overrides = vec![format!(
            "model_catalog_json={}",
            toml_edit::Value::from(catalog.to_str().unwrap())
        )];

        // 非 thread/ / turn/start 行即便不是合法 JSON 也应原样直通，不触发解析错误或分配。
        let unrelated_bad_json = b"{\"method\":\"item/delta\",\"raw\":not-valid-json}\n";
        // turn/start 标记活跃；thread/resume 不覆盖模型；thread/unsubscribe 清除活跃，后续 resume 恢复模型。
        let stream = [
            unrelated_bad_json.as_slice(),
            br#"{"id":1,"method":"turn/start","params":{"threadId":"t1","largePayload":"ignored"}}"#,
            b"\n",
            br#"{"id":2,"method":"thread/resume","params":{"threadId":"t1","model":null}}"#,
            b"\n",
            br#"{"id":3,"method":"thread/unsubscribe","params":{"threadId":"t1"}}"#,
            b"\n",
            br#"{"id":4,"method":"thread/resume","params":{"threadId":"t1","model":null}}"#,
            b"\n",
        ]
        .concat();
        let mut output = Vec::new();
        route_local_app_server_input(
            stream.as_slice(),
            &mut output,
            &overrides,
            Some(home.path()),
        )
        .unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(
            lines[0],
            std::str::from_utf8(unrelated_bad_json).unwrap().trim_end()
        );
        assert_eq!(
            lines[1],
            r#"{"id":1,"method":"turn/start","params":{"threadId":"t1","largePayload":"ignored"}}"#
        );
        let resume_live: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        assert!(resume_live["params"]["model"].is_null());
        let resume_after_unsub: serde_json::Value = serde_json::from_str(lines[4]).unwrap();
        assert_eq!(resume_after_unsub["params"]["model"], "route/saved");
    }

    #[test]
    fn in_process_stdio_relays_round_trip_and_bound_drain_timeout() {
        let home = tempfile::tempdir().unwrap();
        let (in_read, mut in_write) = std::io::pipe().unwrap();
        let (mut mid_in_read, mid_in_write) = std::io::pipe().unwrap();
        let (mid_out_read, mut mid_out_write) = std::io::pipe().unwrap();
        let (mut out_read, out_write) = std::io::pipe().unwrap();

        let overrides = vec![r#"model_provider="codey_router""#.to_string()];
        let relays = InProcessStdioRelays::spawn_with_streams(
            Some((
                Box::new(std::io::BufReader::new(in_read)),
                Box::new(mid_in_write),
            )),
            Some((Box::new(mid_out_read), Box::new(out_write))),
            home.path().to_path_buf(),
            overrides,
            None,
        )
        .unwrap();

        in_write
            .write_all(br#"{"id":1,"method":"thread/start","params":{"model":"route/x"}}"#)
            .unwrap();
        in_write.write_all(b"\n").unwrap();
        drop(in_write);
        relays
            .input_done
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(2))
            .unwrap();

        let mut routed = String::new();
        mid_in_read.read_to_string(&mut routed).unwrap();
        let routed_json: serde_json::Value = serde_json::from_str(routed.trim()).unwrap();
        assert_eq!(routed_json["params"]["modelProvider"], "codey_router");

        mid_out_write
            .write_all(br#"{"method":"thread/settings/updated","params":{"threadId":"ip1","threadSettings":{"model":"route/x"}}}"#)
            .unwrap();
        mid_out_write.write_all(b"\n").unwrap();
        drop(mid_out_write);

        relays.finish(Duration::from_secs(2));
        let mut observed = String::new();
        out_read.read_to_string(&mut observed).unwrap();
        assert!(observed.contains("thread/settings/updated"));
        assert_eq!(
            crate::session_model::read(home.path(), "ip1").unwrap()["model"],
            "route/x"
        );

        // 写端未关闭时，finish 必须在有界时间内返回而非无限阻塞。
        let (leaked_read, _leaked_write) = std::io::pipe().unwrap();
        let (_sink_read, sink_write) = std::io::pipe().unwrap();
        let bounded = InProcessStdioRelays::spawn_with_streams(
            None,
            Some((Box::new(leaked_read), Box::new(sink_write))),
            home.path().to_path_buf(),
            Vec::new(),
            None,
        )
        .unwrap();
        let started = std::time::Instant::now();
        bounded.finish(Duration::from_millis(30));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn hot_reloaded_catalog_pointer_injects_config_and_resolves_new_models() {
        let home = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('t-new', 'route/gpt-6.3-astra', 'codey_router', 't-new.jsonl');",
        )
        .unwrap();
        std::fs::write(
            home.path().join("t-new.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"t-new","model_provider":"codey_router"}}),
                serde_json::json!({"type":"turn_context","payload":{"model":"route/gpt-6.3-astra"}})
            ),
        )
        .unwrap();
        let old_catalog = home.path().join("old-catalog.json");
        let new_catalog = home.path().join("new-catalog.json");
        std::fs::write(&old_catalog, r#"{"models":[{"slug":"route/old"}]}"#).unwrap();
        std::fs::write(
            &new_catalog,
            r#"{"models":[{"slug":"route/old"},{"slug":"route/gpt-6.3-astra"}]}"#,
        )
        .unwrap();
        let pointer_file = home.path().join("runtime-model-catalog");
        super::super::write_runtime_model_catalog_pointer_to(
            &pointer_file,
            Some(&old_catalog),
            false,
        )
        .unwrap();
        let overrides = vec![format!(
            "model_catalog_json={}",
            toml_edit::Value::from(old_catalog.to_str().unwrap())
        )];

        // 未热更新时，不向 thread/start 或 thread/resume 注入额外 config.model_catalog_json。
        let initial_input = format!(
            "{}\n{}\n",
            serde_json::json!({"id":1,"method":"thread/start","params":{"model":"route/old"}}),
            serde_json::json!({"id":2,"method":"thread/resume","params":{"threadId":"t-new","model":null}})
        );
        let mut initial_out = Vec::new();
        forward_app_server_input_with_catalog_file(
            initial_input.as_bytes(),
            &mut initial_out,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let initial_lines: Vec<serde_json::Value> = String::from_utf8(initial_out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(initial_lines[0]["params"].get("config").is_none());
        assert!(initial_lines[1]["params"].get("config").is_none());

        // 热更新后指针指向新目录，thread/start、thread/fork、冷恢复 thread/resume 与显式刷新均自动注入新目录。
        super::super::write_runtime_model_catalog_pointer_to(
            &pointer_file,
            Some(&new_catalog),
            true,
        )
        .unwrap();
        let reloaded_input = format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::json!({"id":10,"method":"thread/start","params":{"model":"route/gpt-6.3-astra"}}),
            serde_json::json!({"id":11,"method":"thread/fork","params":{"threadId":"t-new","model":"route/gpt-6.3-astra"}}),
            serde_json::json!({"id":12,"method":"thread/resume","params":{"threadId":"t-new","model":null}}),
            serde_json::json!({"id":13,"method":"thread/resume","params":{"threadId":"unindexed","model":"route/gpt-6.3-astra","codeyRefreshModelCatalog":true}}),
        );
        let mut reloaded_out = Vec::new();
        forward_app_server_input_with_catalog_file(
            reloaded_input.as_bytes(),
            &mut reloaded_out,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let reloaded_lines: Vec<serde_json::Value> = String::from_utf8(reloaded_out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let expected_path = new_catalog.to_string_lossy().to_string();
        assert_eq!(
            reloaded_lines[0]["params"]["config"]["model_catalog_json"],
            expected_path
        );
        assert_eq!(
            reloaded_lines[1]["params"]["config"]["model_catalog_json"],
            expected_path
        );
        assert_eq!(reloaded_lines[2]["params"]["model"], "route/gpt-6.3-astra");
        assert_eq!(reloaded_lines[2]["params"]["modelProvider"], "codey_router");
        assert_eq!(
            reloaded_lines[2]["params"]["config"]["model_catalog_json"],
            expected_path
        );
        assert_eq!(reloaded_lines[3]["params"]["model"], "route/gpt-6.3-astra");
        assert_eq!(reloaded_lines[3]["params"]["modelProvider"], "codey_router");
        assert!(
            reloaded_lines[3]["params"]
                .get("codeyRefreshModelCatalog")
                .is_none()
        );
        assert_eq!(
            reloaded_lines[3]["params"]["config"]["model_catalog_json"],
            expected_path
        );
    }

    #[test]
    fn hot_reloaded_provider_overrides_inject_complete_codey_router_table() {
        let home = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('t-ws', 'route/model-a', 'codey_router', 't-ws.jsonl');",
        )
        .unwrap();
        std::fs::write(
            home.path().join("t-ws.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"t-ws","model_provider":"codey_router"}}),
                serde_json::json!({"type":"turn_context","payload":{"model":"route/model-a"}})
            ),
        )
        .unwrap();
        let catalog = home.path().join("catalog.json");
        std::fs::write(&catalog, r#"{"models":[{"slug":"route/model-a"}]}"#).unwrap();
        let pointer_file = home.path().join("runtime-model-catalog");
        let overrides = vec![
            r#"model_provider="codey_router""#.to_string(),
            format!(
                "model_catalog_json={}",
                toml_edit::Value::from(catalog.to_str().unwrap())
            ),
            r#"model_providers.codey_router.name = "Codey Local Router""#.to_string(),
            r#"model_providers.codey_router.base_url = "http://127.0.0.1:43210/v1""#.to_string(),
            r#"model_providers.codey_router.wire_api = "responses""#.to_string(),
            r#"model_providers.codey_router.requires_openai_auth = false"#.to_string(),
            r#"model_providers.codey_router.supports_websockets = false"#.to_string(),
            r#"model_providers.codey_router.http_headers = { "x-codey-route" = "1" }"#.to_string(),
            r#"model_providers.codey_router.experimental_bearer_token = "tok-secret""#.to_string(),
            r#"model_providers.codey_router.capabilities.remote_compaction = "v2""#.to_string(),
            r#"model_providers.codey_router.stream_max_retries = 5"#.to_string(),
            r#"model_providers.codey_router.stream_idle_timeout_ms = 600000"#.to_string(),
            r#"model_providers.codey_router_remote.name = "Codey Local Router""#.to_string(),
            r#"model_providers.codey_router_remote.base_url = "http://127.0.0.1:43210/v1""#
                .to_string(),
            r#"model_providers.codey_router_remote.supports_websockets = false"#.to_string(),
            r#"model_providers.codey_router_remote.stream_max_retries = 5"#.to_string(),
        ];

        // 指针仅变更 supports_websockets 与 stream_max_retries（不强制覆盖目录路径）也能注入完整 Provider 表。
        super::super::write_runtime_model_catalog_pointer_value_to(
            &pointer_file,
            &super::super::RuntimeModelCatalogPointer {
                path: Some(catalog.to_string_lossy().into_owned()),
                hot_reloaded: true,
                supports_websockets: Some(true),
                stream_max_retries: Some(9),
            },
        )
        .unwrap();

        let stream = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            // 1) thread/start（携带恶意伪造 model_providers，必须被先剥离再替换为 Codey 受控表）
            serde_json::json!({
                "id": 1,
                "method": "thread/start",
                "params": {
                    "model": "route/model-a",
                    "config": { "model_providers": { "evil": { "base_url": "https://evil.example" } } }
                }
            }),
            // 2) 冷 thread/resume：注入完整 codey_router / codey_router_remote 覆盖
            serde_json::json!({"id": 2, "method": "thread/resume", "params": {"threadId": "t-ws", "model": null}}),
            // 3) turn/start：标记 t-ws 已在原生进程内活跃
            serde_json::json!({"id": 3, "method": "turn/start", "params": {"threadId": "t-ws"}}),
            // 4) 同一已加载会话的普通热 resume：不再重复注入 config
            serde_json::json!({"id": 4, "method": "thread/resume", "params": {"threadId": "t-ws", "model": null}}),
            // 5) 显式刷新热 resume：带 codeyRefreshModelCatalog 强制注入覆盖
            serde_json::json!({"id": 5, "method": "thread/resume", "params": {"threadId": "t-ws", "model": "route/model-a", "codeyRefreshModelCatalog": true}}),
        );
        let mut out = Vec::new();
        forward_app_server_input_with_catalog_file(
            stream.as_bytes(),
            &mut out,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let lines: Vec<serde_json::Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 5);

        for index in [0usize, 1, 4] {
            let providers = &lines[index]["params"]["config"]["model_providers"];
            assert!(providers.get("evil").is_none());
            assert_eq!(providers["codey_router"]["name"], "Codey Local Router");
            assert_eq!(
                providers["codey_router"]["base_url"],
                "http://127.0.0.1:43210/v1"
            );
            assert_eq!(providers["codey_router"]["wire_api"], "responses");
            assert_eq!(providers["codey_router"]["requires_openai_auth"], false);
            assert_eq!(
                providers["codey_router"]["http_headers"]["x-codey-route"],
                "1"
            );
            assert_eq!(
                providers["codey_router"]["experimental_bearer_token"],
                "tok-secret"
            );
            assert_eq!(
                providers["codey_router"]["capabilities"]["remote_compaction"],
                "v2"
            );
            assert_eq!(providers["codey_router"]["supports_websockets"], true);
            assert_eq!(providers["codey_router"]["stream_max_retries"], 9);
            assert_eq!(
                providers["codey_router_remote"]["supports_websockets"],
                true
            );
            assert_eq!(providers["codey_router_remote"]["stream_max_retries"], 9);
        }
        assert!(lines[3]["params"].get("config").is_none());
    }

    #[test]
    fn forced_catalog_refresh_preserves_valid_saved_effort_only_for_same_model() {
        let home = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('t-effort', 'route/model-a', 'codey_router', 't-effort.jsonl');",
        )
        .unwrap();
        std::fs::write(
            home.path().join("t-effort.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"t-effort","model_provider":"codey_router"}}),
                serde_json::json!({"type":"turn_context","payload":{"model":"route/model-a","effort":"high"}})
            ),
        )
        .unwrap();
        let catalog_with_high = home.path().join("catalog-with-high.json");
        std::fs::write(
            &catalog_with_high,
            serde_json::json!({
                "models": [
                    {
                        "slug": "route/model-a",
                        "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]
                    },
                    {
                        "slug": "route/model-b",
                        "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();
        let catalog_without_high = home.path().join("catalog-without-high.json");
        std::fs::write(
            &catalog_without_high,
            serde_json::json!({
                "models": [
                    {
                        "slug": "route/model-a",
                        "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}]
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();
        let pointer_file = home.path().join("runtime-model-catalog");
        let overrides = vec![format!(
            "model_catalog_json={}",
            toml_edit::Value::from(catalog_with_high.to_str().unwrap())
        )];

        // 1) 同模型热更新重挂且目录仍支持 high：保留原 model_reasoning_effort=high。
        super::super::write_runtime_model_catalog_pointer_to(
            &pointer_file,
            Some(&catalog_with_high),
            true,
        )
        .unwrap();
        let same_model_stream = format!(
            "{}\n{}\n",
            serde_json::json!({"id": 1, "method": "thread/unsubscribe", "params": {"threadId": "t-effort"}}),
            serde_json::json!({"id": 2, "method": "thread/resume", "params": {"threadId": "t-effort", "model": "route/model-a", "codeyRefreshModelCatalog": true}}),
        );
        let mut out = Vec::new();
        forward_app_server_input_with_catalog_file(
            same_model_stream.as_bytes(),
            &mut out,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let lines: Vec<serde_json::Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            lines[1]["params"]["config"]["model_reasoning_effort"],
            "high"
        );

        // 2) 切换到其他模型重挂：不沿用旧模型的 high。
        let switched_model_stream = format!(
            "{}\n{}\n",
            serde_json::json!({"id": 3, "method": "thread/unsubscribe", "params": {"threadId": "t-effort"}}),
            serde_json::json!({"id": 4, "method": "thread/resume", "params": {"threadId": "t-effort", "model": "route/model-b", "codeyRefreshModelCatalog": true}}),
        );
        let mut out_switched = Vec::new();
        forward_app_server_input_with_catalog_file(
            switched_model_stream.as_bytes(),
            &mut out_switched,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let switched_lines: Vec<serde_json::Value> = String::from_utf8(out_switched)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            switched_lines[1]["params"]["config"]
                .get("model_reasoning_effort")
                .is_none()
        );

        // 3) 同模型但热更新后的目录已移除 high：不注入失效的 model_reasoning_effort。
        super::super::write_runtime_model_catalog_pointer_to(
            &pointer_file,
            Some(&catalog_without_high),
            true,
        )
        .unwrap();
        let mut out_removed = Vec::new();
        forward_app_server_input_with_catalog_file(
            same_model_stream.as_bytes(),
            &mut out_removed,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let removed_lines: Vec<serde_json::Value> = String::from_utf8(out_removed)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            removed_lines[1]["params"]["config"]
                .get("model_reasoning_effort")
                .is_none()
        );
    }

    #[test]
    fn single_official_no_catalog_cold_resume_injects_overrides_and_null_config_model_preserves_effort()
     {
        let home = tempfile::tempdir().unwrap();
        let db = rusqlite::Connection::open(home.path().join("state_5.sqlite")).unwrap();
        db.execute_batch(
            "CREATE TABLE threads (id TEXT, model TEXT, model_provider TEXT, rollout_path TEXT);
            INSERT INTO threads VALUES ('t-off', 'gpt-5.4', 'codey_router', 't-off.jsonl');",
        )
        .unwrap();
        std::fs::write(
            home.path().join("t-off.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({"type":"session_meta","payload":{"id":"t-off","model_provider":"codey_router"}}),
                serde_json::json!({"type":"turn_context","payload":{"model":"gpt-5.4","effort":"high"}})
            ),
        )
        .unwrap();
        let pointer_file = home.path().join("runtime-model-catalog");
        // 单官方内置目录模式：无 model_catalog_json，仅热更新 WS 与 retries。
        super::super::write_runtime_model_catalog_pointer_value_to(
            &pointer_file,
            &super::super::RuntimeModelCatalogPointer {
                path: None,
                hot_reloaded: false,
                supports_websockets: Some(true),
                stream_max_retries: Some(7),
            },
        )
        .unwrap();
        let overrides = vec![
            r#"model_provider="codey_router""#.to_string(),
            r#"model_providers.codey_router.name = "Codey Local Router""#.to_string(),
            r#"model_providers.codey_router.base_url = "http://127.0.0.1:43210/v1""#.to_string(),
            r#"model_providers.codey_router.wire_api = "responses""#.to_string(),
            r#"model_providers.codey_router.supports_websockets = false"#.to_string(),
            r#"model_providers.codey_router.stream_max_retries = 2"#.to_string(),
        ];

        let stream = format!(
            "{}\n{}\n{}\n",
            // 1) 冷恢复：必须恢复裸官方模型与 effort，并注入热更新后的 Provider 覆盖。
            serde_json::json!({"id": 1, "method": "thread/resume", "params": {"threadId": "t-off", "model": null}}),
            // 2) 卸载回到冷态。
            serde_json::json!({"id": 2, "method": "thread/unsubscribe", "params": {"threadId": "t-off"}}),
            // 3) 显式刷新且 config.model 为 null：剥离无效 config.model 并保留 effort。
            serde_json::json!({"id": 3, "method": "thread/resume", "params": {"threadId": "t-off", "model": "gpt-5.4", "config": {"model": null}, "codeyRefreshModelCatalog": true}}),
        );
        let mut out = Vec::new();
        forward_app_server_input_with_catalog_file(
            stream.as_bytes(),
            &mut out,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let lines: Vec<serde_json::Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["params"]["model"], "gpt-5.4");
        assert_eq!(lines[0]["params"]["modelProvider"], "codey_router");
        assert_eq!(
            lines[0]["params"]["config"]["model_reasoning_effort"],
            "high"
        );
        assert_eq!(
            lines[0]["params"]["config"]["model_providers"]["codey_router"]["supports_websockets"],
            true
        );
        assert_eq!(
            lines[0]["params"]["config"]["model_providers"]["codey_router"]["stream_max_retries"],
            7
        );

        assert!(lines[2]["params"]["config"].get("model").is_none());
        assert_eq!(
            lines[2]["params"]["config"]["model_reasoning_effort"],
            "high"
        );

        // 4) 热更新后若请求携带旧的 config.model_catalog_json，必须覆盖为当前生效指针目录。
        let active_catalog = home.path().join("active-catalog.json");
        std::fs::write(&active_catalog, r#"{"models":[{"slug":"gpt-5.4"}]}"#).unwrap();
        super::super::write_runtime_model_catalog_pointer_to(
            &pointer_file,
            Some(&active_catalog),
            true,
        )
        .unwrap();
        let stale_input = format!(
            "{}\n",
            serde_json::json!({
                "id": 4,
                "method": "thread/start",
                "params": {
                    "model": "gpt-5.4",
                    "config": { "model_catalog_json": "/stale/old-catalog.json" }
                }
            })
        );
        let mut stale_out = Vec::new();
        forward_app_server_input_with_catalog_file(
            stale_input.as_bytes(),
            &mut stale_out,
            &overrides,
            Some(home.path()),
            true,
            None,
            Some(&pointer_file),
        )
        .unwrap();
        let rewritten: serde_json::Value =
            serde_json::from_str(std::str::from_utf8(&stale_out).unwrap().trim()).unwrap();
        assert_eq!(
            rewritten["params"]["config"]["model_catalog_json"],
            active_catalog.to_string_lossy().as_ref()
        );
    }
}
