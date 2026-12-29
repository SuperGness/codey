use super::*;

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildProcessState {
    Running,
    Exited(Option<i32>),
    Untracked,
}

#[cfg(windows)]
async fn child_process_state(child: &Arc<Mutex<Option<Child>>>) -> ChildProcessState {
    let mut slot = child.lock().await;
    let state = match slot.as_mut() {
        Some(process) => match process.try_wait() {
            Ok(Some(status)) => ChildProcessState::Exited(status.code()),
            Ok(None) => ChildProcessState::Running,
            Err(_) => ChildProcessState::Running,
        },
        None => ChildProcessState::Untracked,
    };
    if matches!(state, ChildProcessState::Exited(_)) {
        slot.take();
    }
    state
}

fn record_codex_exit_watch_started(process_id: Option<u32>, source: &str) -> Instant {
    let watched_at = Instant::now();
    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
        "launcher.codex_exit_watch_started",
        serde_json::json!({
            "codeyProcessId": std::process::id(),
            "processId": process_id,
            "source": source,
        }),
    );
    watched_at
}

fn record_codex_exit(
    process_id: Option<u32>,
    source: &str,
    watched_at: Instant,
    exit_code: Option<i64>,
    success: Option<bool>,
) {
    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
        "launcher.codex_exited",
        serde_json::json!({
            "codeyProcessId": std::process::id(),
            "processId": process_id,
            "source": source,
            "watchedForMs": watched_at.elapsed().as_millis(),
            "exitCode": exit_code,
            "exitCodeHex": exit_code.map(|code| format!("0x{:08X}", code as u32)),
            "success": success,
        }),
    );
    let _ = codey_runtime_core::diagnostic_log::flush_diagnostic_log();
}

#[cfg(not(windows))]
pub(super) fn spawn_codex_exit_watcher(
    child: Arc<Mutex<Option<Child>>>,
    codex_exited: Arc<AtomicBool>,
) -> (
    oneshot::Sender<()>,
    oneshot::Receiver<CodexExit>,
    tokio::task::JoinHandle<()>,
) {
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    let (exit_tx, exit_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let Some(mut process) = child.lock().await.take() else {
            return;
        };
        // macOS app bundles are held by `open -W`; this is the exact launched
        // child, which can differ from the Electron main process PID.
        let process_id = process.id();
        let watched_at = record_codex_exit_watch_started(process_id, "direct_child");
        let wait_result = tokio::select! {
            _ = &mut shutdown_rx => None,
            result = process.wait() => Some(result),
        };
        let natural_exit = match wait_result {
            Some(Ok(status)) => {
                record_codex_exit(
                    process_id,
                    "direct_child",
                    watched_at,
                    status.code().map(i64::from),
                    Some(status.success()),
                );
                Some(CodexExit {
                    platform: std::env::consts::OS,
                    exit_code: status.code().map(i64::from),
                })
            }
            Some(Err(error)) => {
                error_log::record_failure(
                    "process_watch_failed",
                    "wait_for_codex_exit",
                    error.to_string(),
                    serde_json::json!({
                        "processId": process_id,
                    }),
                );
                *child.lock().await = Some(process);
                None
            }
            None => {
                *child.lock().await = Some(process);
                None
            }
        };
        if let Some(exit) = natural_exit {
            codex_exited.store(true, Ordering::Release);
            let _ = exit_tx.send(exit);
        }
    });
    (shutdown_tx, exit_rx, task)
}

#[cfg(windows)]
pub(super) fn spawn_codex_exit_watcher(
    child: Arc<Mutex<Option<Child>>>,
    process_id: Option<u32>,
    startup_process: Option<WindowsStartupProcess>,
    codex_exited: Arc<AtomicBool>,
) -> (
    oneshot::Sender<()>,
    oneshot::Receiver<CodexExit>,
    tokio::task::JoinHandle<()>,
) {
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    let (exit_tx, exit_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let mut watched_process_id = match startup_process
            .as_ref()
            .map(WindowsStartupProcess::process_id)
            .or(process_id)
        {
            Some(process_id) => Some(process_id),
            None => child.lock().await.as_ref().and_then(Child::id),
        };
        let mut source = if startup_process.is_some() {
            "windows_desktop_process"
        } else if process_id.is_some() {
            "windows_process_wait"
        } else {
            "direct_child"
        };
        let watched_at = record_codex_exit_watch_started(watched_process_id, source);
        let mut exit_code = None;
        let natural_exit = if let Some(mut process) = startup_process {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break false,
                    _ = interval.tick() => match process.refresh() {
                        Ok(true) => {
                            watched_process_id = Some(process.process_id());
                            let _ = child_process_state(&child).await;
                        }
                        Ok(false) => {
                            watched_process_id = Some(process.process_id());
                            let _ = child_process_state(&child).await;
                            exit_code = process.exit_code().ok().flatten();
                            break true;
                        }
                        Err(error) => {
                            watched_process_id = Some(process.process_id());
                            error_log::record_failure(
                                "process_watch_failed",
                                "track_windows_codex_desktop_process",
                                format!("{error:#}"),
                                serde_json::json!({ "processId": process.process_id() }),
                            );
                        }
                    }
                }
            }
        } else if let Some(process_id) = process_id {
            tokio::select! {
                _ = &mut shutdown_rx => false,
                result = codey_runtime_core::launcher::wait_for_windows_process_exit(process_id) => {
                    match result {
                        Ok(code) => {
                            exit_code = code;
                            true
                        }
                        Err(error) => {
                            error_log::record_failure(
                                "process_watch_failed",
                                "wait_for_windows_codex_exit",
                                format!("{error:#}"),
                                serde_json::json!({
                                    "processId": process_id,
                                }),
                            );
                            eprintln!("等待 Windows Codex 进程退出失败：{error:#}");
                            source = "windows_process_probe";
                            let mut interval = tokio::time::interval(Duration::from_secs(1));
                            loop {
                                tokio::select! {
                                    _ = &mut shutdown_rx => break false,
                                    _ = interval.tick() => {
                                        if process_probe_confirms_exit(
                                            codey_runtime_core::windows_process_is_running(process_id),
                                            Some(process_id),
                                        ) {
                                            break true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break false,
                    _ = interval.tick() => match child_process_state(&child).await {
                        ChildProcessState::Running => {}
                        ChildProcessState::Exited(code) => {
                            exit_code = code.map(|code| code as u32);
                            break true;
                        }
                        ChildProcessState::Untracked => break false,
                    }
                }
            }
        };
        if natural_exit {
            record_codex_exit(
                watched_process_id,
                source,
                watched_at,
                exit_code.map(i64::from),
                exit_code.map(|code| code == 0),
            );
            codex_exited.store(true, Ordering::Release);
            let _ = exit_tx.send(CodexExit {
                platform: "windows",
                exit_code: exit_code.map(i64::from),
            });
        }
    });
    (shutdown_tx, exit_rx, task)
}

pub(super) struct SpawnedCodex {
    pub(super) child: Option<Child>,
    pub(super) process_id: Option<u32>,
    #[cfg(windows)]
    pub(super) startup_process: Option<WindowsStartupProcess>,
    #[cfg(unix)]
    pub(super) unix_processes: UnixCodexProcesses,
    pub(super) performance_status: String,
    pub(super) performance_detail: String,
    /// 已确认的主进程注入路径；目前只有 `cli`（CLI 包装器），未确认时为空。
    pub(super) startup_injection_mode: String,
}

/// Whether this app directory is launched through Microsoft Store activation.
///
/// Such a launch is activated over COM rather than started as a child process,
/// so the runtime may drop the environment Codey would otherwise inherit, and
/// its package files are protected against modification.
///
/// Windows only: macOS starts a `.app` through `open -n`, which passes the
/// launch environment explicitly, so a Mac App Store copy needs no separate
/// channel decision. Never call this from the macOS branch.
#[cfg(any(windows, test))]
fn windows_app_dir_supports_packaged_activation(app_dir: &std::path::Path) -> bool {
    codey_runtime_core::app_paths::packaged_app_user_model_id(app_dir).is_some()
}

pub(super) struct CodexLaunchOptions<'a> {
    #[cfg(windows)]
    pub local_router_enabled: bool,
    pub gpu_launch_mode: GpuLaunchMode,
    pub launch_proxy: Option<&'a crate::launch_proxy::CodexLaunchProxy>,
    #[cfg(any(windows, target_os = "macos"))]
    pub native_resume_url: Option<&'a str>,
}

#[cfg_attr(
    not(windows),
    allow(clippy::ptr_arg, reason = "Windows 启动重试需要替换调用方的应用目录")
)]
pub(super) async fn spawn_codex(
    app_dir: &mut PathBuf,
    debug_port: u16,
    disable_codex_pet: bool,
    subagent_gate_active: bool,
    misc_model: Option<String>,
    options: CodexLaunchOptions<'_>,
    runtime_config_overrides: &[String],
) -> Result<SpawnedCodex> {
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = (
        disable_codex_pet,
        subagent_gate_active,
        misc_model,
        runtime_config_overrides,
    );
    #[cfg(any(windows, target_os = "macos"))]
    let _ = disable_codex_pet;
    let mut runtime_arguments = codex_runtime_arguments(
        options.gpu_launch_mode,
        !cfg!(target_os = "macos"),
        cfg!(windows),
    );
    if let Some(proxy) = options.launch_proxy {
        runtime_arguments.push(proxy.chromium_argument());
    }
    let launch_proxy_environment = options
        .launch_proxy
        .map(crate::launch_proxy::CodexLaunchProxy::environment);

    #[cfg(windows)]
    {
        // 唯一的进程注入入口是 CLI 包装器：Codex 原生读取 CODEX_CLI_PATH，
        // Electron fuse 关闭 NODE_OPTIONS 与 --inspect 后不再依赖二者。
        let mut attempt = 0;
        loop {
            attempt += 1;
            *app_dir = refresh_windows_packaged_app_dir(app_dir)?;
            codey_runtime_core::app_paths::validate_codex_app_dir(app_dir)?;
            error_log::refresh_codex_app_version(Some(app_dir), None);
            // Store 使用原生激活，包装器环境走受限通道投递。
            let packaged_activation = windows_app_dir_supports_packaged_activation(app_dir);

            let (wrapper, wrapper_preparation_error) = match prepare_cli_wrapper(
                app_dir,
                subagent_gate_active,
                runtime_config_overrides,
                misc_model.as_deref(),
                options.native_resume_url,
            )
            .await
            {
                Ok(wrapper) => (Some(wrapper), None),
                Err(error) => {
                    error_log::record_failure(
                        "compatibility_fallback",
                        "prepare_windows_codex_cli_wrapper",
                        format!("{error:#}"),
                        serde_json::json!({ "platform": "windows" }),
                    );
                    (None, Some(error))
                }
            };
            let Some(wrapper) = wrapper else {
                // 唯一兼容入口在启动前就不可用：直接降级，不启动注定要被停掉的进程。
                let error = wrapper_preparation_error
                    .unwrap_or_else(|| anyhow::anyhow!("Codex CLI 兼容入口不可用"));
                return launch_windows_codex_without_compatibility(
                    app_dir,
                    debug_port,
                    &runtime_arguments,
                    runtime_config_overrides,
                    subagent_gate_active || misc_model.is_some(),
                    launch_proxy_environment.as_deref(),
                    format!("启动尝试 {attempt}/2：Codex CLI 兼容入口不可用：{error:#}"),
                )
                .await;
            };
            let mut launch_environment = wrapper.environment.clone();
            if let Some(environment) = &launch_proxy_environment {
                launch_environment.extend(environment.iter().cloned());
            }
            // 包装器是唯一入口：受限启动必须带着环境落进 Codex，否则宁可降级。
            let constrained = !runtime_config_overrides.is_empty()
                || subagent_gate_active
                || misc_model.is_some();
            let wrapper_environment_required = constrained;
            let launch = spawn_windows_codex(
                app_dir,
                debug_port,
                &runtime_arguments,
                &launch_environment,
                wrapper_environment_required || options.launch_proxy.is_some(),
            )
            .await;
            let (mut spawned, wrapper_environment_applied) = match launch {
                Ok(launch) => launch,
                Err(error) => {
                    let retry = should_retry_startup(&error, attempt);
                    error_log::record_failure(
                        "launch_failed",
                        "spawn_windows_codex",
                        format!("启动尝试 {attempt}/2：{error:#}"),
                        serde_json::json!({
                            "startupAttempt": attempt,
                            "retryable": retry,
                            "packagedActivation": packaged_activation,
                            "wrapperEnvironmentRequired": wrapper_environment_required,
                            // The other half of the Store launch decision: a
                            // configured home forces the environment even when
                            // an injection channel needs none.
                            "codexHomeEnvironmentRequired": requires_codex_home_environment(
                                std::env::var_os("CODEX_HOME").as_deref(),
                            ),
                            "runtimeOverrideCount": runtime_config_overrides.len(),
                            "subagentGateActive": subagent_gate_active,
                        }),
                    );
                    if retry {
                        continue;
                    }
                    return Err(error).context(format!("启动尝试 {attempt}/2：启动 Codex 失败"));
                }
            };
            // Each attempt gets its own readiness budget. Cleanup and Store
            // activation must not consume the next attempt's window.
            let deadline =
                tokio::time::Instant::now() + crate::codex_startup_patch::STARTUP_CLI_READY_TIMEOUT;
            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                "launcher.windows_startup_attempt",
                serde_json::json!({
                    "attempt": attempt,
                    "packagedActivation": packaged_activation,
                    "processId": spawned.process_id,
                    "wrapperEnvironmentApplied": wrapper_environment_applied,
                }),
            );
            let wrapper_handshake = wrapper_environment_applied.then(|| wrapper.into_handshake());
            let Some(wrapper_handshake) = wrapper_handshake else {
                // The process is already running without the wrapper
                // environment. It carries no constraints (see above), so keep
                // it instead of stopping and relaunching the same configuration.
                let startup_error = format!(
                    "启动尝试 {attempt}/2：Windows 未能应用 CLI 兼容环境，详见启动错误日志"
                );
                spawned.performance_status = "degraded".to_string();
                spawned.performance_detail =
                    "Codex 已启动，但部分启动设置未能应用；页面功能以检测结果为准，下次启动将重试"
                        .to_string();
                error_log::record_failure(
                    "patch_degraded",
                    "start_without_startup_patch",
                    startup_error,
                    serde_json::json!({
                        "platform": "windows",
                        "processId": spawned.process_id,
                    }),
                );
                return Ok(spawned);
            };
            let startup_result =
                confirm_cli_wrapper_startup(wrapper_handshake, deadline, Some(&mut spawned)).await;

            match startup_result {
                Ok(()) => {
                    let _ = spawned_codex_alive(&mut spawned).await;
                    spawned.startup_injection_mode = "cli".to_string();
                    spawned.performance_status = "ready".to_string();
                    spawned.performance_detail = "Codex 启动成功".to_string();
                    return Ok(spawned);
                }
                Err(error) => {
                    let retryable = startup_error_allows_retry(&error);
                    // 启动入口的桌面子进程由进程跟踪器继续观察；无后继的正常
                    // 退出仍可能来自 Electron 的单实例转交。
                    let single_instance_exit = error
                        .downcast_ref::<crate::codex_startup_patch::StartupProcessExited>()
                        .is_some_and(|exited| exited.exit_code == Some(0));
                    let mut startup_error = format!("启动尝试 {attempt}/2：{error:#}");
                    error_log::record_failure(
                        "patch_failed",
                        "confirm_cli_wrapper_startup",
                        startup_error.clone(),
                        serde_json::json!({
                            "platform": "windows",
                            "processId": spawned.process_id,
                            "startupAttempt": attempt,
                            "processes": windows_startup_process_details(app_dir, spawned.process_id),
                            "retryable": retryable,
                            "singleInstanceExitSuspected": single_instance_exit,
                            "remainingBudgetMs": deadline.saturating_duration_since(tokio::time::Instant::now()).as_millis(),
                            "runtimeConfigOverrideCount": runtime_config_overrides.len(),
                        }),
                    );
                    if let Err(cleanup_error) =
                        stop_windows_spawned_codex(&mut spawned, app_dir).await
                    {
                        return Err(PendingStartupFailure {
                            cleanup: Arc::new(PendingRuntimeCleanup {
                                home: codex_home().to_path_buf(),
                                app_dir: app_dir.clone(),
                                process_id: spawned.process_id,
                                child: Arc::new(Mutex::new(spawned.child.take())),
                                local_router_enabled: options.local_router_enabled,
                                local_router: Mutex::new(None),
                            }),
                            message: format!(
                                "Codex 启动兼容方案未能安装，且无法安全清理启动进程：{startup_error}；{cleanup_error:#}"
                            ),
                        }
                        .into());
                    }
                    if single_instance_exit {
                        // Report other installations without stopping them;
                        // only the selected installation may be restarted.
                        match stop_running_windows_codex_instances(app_dir).await {
                            Ok(instances) if instances.is_empty() => startup_error.push_str(
                                "；退出码 0 通常表示已有 Codex 实例占用了单实例锁，请确认其他客户端已正常退出后重试",
                            ),
                            Ok(instances) => startup_error.push_str(&format!(
                                "；已停止所选安装目录的 Codex 实例：{}",
                                windows_codex_instances_summary(&instances)
                            )),
                            Err(sweep_error) => anyhow::bail!(
                                "{startup_error}；无法确认所选客户端可以重新启动：{sweep_error:#}"
                            ),
                        }
                    }
                    // 丢失的握手或提前退出可再试一次：包装器在下一轮重新准备。
                    if should_retry_startup(&error, attempt) {
                        continue;
                    }
                    if !runtime_config_overrides.is_empty() {
                        return Err(recovery::recoverable(format!(
                            "Codex 启动兼容方案未能确认 app-server 运行时覆盖；Codey 集成未启用：{startup_error}"
                        )));
                    }
                    if subagent_gate_active || misc_model.is_some() {
                        return Err(recovery::recoverable(format!(
                            "Codex 启动兼容方案未能安装；Codey 集成未启用：{startup_error}"
                        )));
                    }
                    match spawn_windows_codex(
                        app_dir,
                        debug_port,
                        &runtime_arguments,
                        launch_proxy_environment.as_deref().unwrap_or(&[]),
                        options.launch_proxy.is_some(),
                    )
                    .await
                    {
                        Ok((mut fallback, _)) => {
                            fallback.performance_status = "degraded".to_string();
                            fallback.performance_detail =
                            "Codex 已启动，但部分启动设置未能应用；页面功能以检测结果为准，下次启动将重试"
                                .to_string();
                            error_log::record_failure(
                                "patch_degraded",
                                "restart_without_startup_patch",
                                startup_error,
                                serde_json::json!({
                                    "platform": "windows",
                                    "processId": fallback.process_id,
                                }),
                            );
                            return Ok(fallback);
                        }
                        Err(fallback_error) => anyhow::bail!(
                            "Codex 启动设置未能应用，且重试启动失败：{startup_error}；{fallback_error:#}"
                        ),
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let is_app_bundle = app_dir.extension().and_then(|value| value.to_str()) == Some("app");
        // 唯一的进程注入入口是 CLI 包装器：Codex 原生读取 CODEX_CLI_PATH，
        // Electron fuse 关闭后 NODE_OPTIONS 与 --inspect 不再可用。
        let wrapper = prepare_cli_wrapper(
            app_dir,
            subagent_gate_active,
            runtime_config_overrides,
            misc_model.as_deref(),
            options.native_resume_url,
        )
        .await
        .map_err(recovery::recoverable)?;
        let mut command = if is_app_bundle {
            build_fresh_macos_open_command(app_dir, debug_port, &runtime_arguments)
        } else {
            build_codex_command(app_dir, debug_port, &runtime_arguments)
        };
        // `.app` 经 open 启动，环境随 --env 参数进入；非 bundle 直接拉起，
        // 由 spawn 环境继承。
        let mut spawned_environment = Vec::new();
        if is_app_bundle {
            add_macos_launch_environment(&mut command, &wrapper.environment)
                .map_err(recovery::recoverable)?;
            if let Some(environment) = &launch_proxy_environment {
                add_macos_launch_environment(&mut command, environment)
                    .map_err(recovery::recoverable)?;
            }
        } else {
            spawned_environment = wrapper.environment.clone();
            if let Some(environment) = &launch_proxy_environment {
                spawned_environment.extend(environment.iter().cloned());
            }
        }
        let app_executable =
            is_app_bundle.then(|| codey_runtime_core::app_paths::build_codex_executable(app_dir));
        let launch_marker = format!("--remote-debugging-port={debug_port}");
        let mut spawned = spawn_command(command, &spawned_environment)?;
        let startup_result = async {
            confirm_cli_wrapper_startup(
                wrapper.into_handshake(),
                tokio::time::Instant::now() + crate::codex_startup_patch::STARTUP_CLI_READY_TIMEOUT,
                Some(&mut spawned),
            )
            .await?;
            if let Some(executable) = &app_executable {
                let processes = crate::process_tree::unix_process_snapshot().await?;
                anyhow::ensure!(
                    spawned
                        .unix_processes
                        .capture_app(&processes, executable, &launch_marker),
                    "未找到本次启动的 Codex 主进程：{}（调试端口 {debug_port}）",
                    executable.display()
                );
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;

        match startup_result {
            Ok(()) => {
                spawned.startup_injection_mode = "cli".to_string();
                spawned.performance_status = "ready".to_string();
                spawned.performance_detail = "Codex 启动成功".to_string();
                Ok(spawned)
            }
            Err(error) => {
                error_log::record_failure(
                    "patch_failed",
                    "confirm_cli_wrapper_startup",
                    format!("{error:#}"),
                    serde_json::json!({
                        "platform": "macos",
                        "processId": spawned.process_id,
                        "processGroupId": spawned.unix_processes.process_group_id,
                    }),
                );
                let stop_result = async {
                    // 握手失败时应用可能已启动，此时还没有保存它的进程身份。
                    let processes = crate::process_tree::unix_process_snapshot().await?;
                    if let Some(executable) = &app_executable {
                        spawned
                            .unix_processes
                            .capture_app(&processes, executable, &launch_marker);
                    }
                    spawned.unix_processes.stop_from_snapshot(processes).await
                }
                .await;
                if let Err(stop_error) = &stop_result {
                    error_log::record_failure(
                        "cleanup_failed",
                        "cleanup_macos_after_startup_patch_failure",
                        format!("{stop_error:#}"),
                        serde_json::json!({
                            "appPath": app_dir,
                            "processId": spawned.process_id,
                            "processGroupId": spawned.unix_processes.process_group_id,
                        }),
                    );
                    eprintln!("Codex 启动补丁失败后的进程清理失败：{stop_error:#}");
                }
                if let Some(child) = spawned.child.take() {
                    reap_child_after_cleanup(child, "reap_child_after_startup_patch_failure").await;
                }
                if let Err(stop_error) = stop_result {
                    anyhow::bail!(
                        "Codex 启动兼容方案未能安装，且无法安全清理旧进程：{error:#}；{stop_error:#}"
                    );
                }
                Err(recovery::recoverable(format!(
                    "Codex 启动兼容方案未能安装：{error:#}"
                )))
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let command = build_codex_command(app_dir, debug_port, &runtime_arguments);
        let mut spawned =
            spawn_command(command, launch_proxy_environment.as_deref().unwrap_or(&[]))?;
        spawned.performance_status = "ready".to_string();
        spawned.performance_detail = "Codex 启动成功".to_string();
        Ok(spawned)
    }
}

#[cfg(any(windows, target_os = "macos"))]
struct CliWrapperLaunch {
    listener: tokio::net::TcpListener,
    token: Vec<u8>,
    marker_path: PathBuf,
    environment: Vec<(String, String)>,
}

#[cfg(any(windows, target_os = "macos"))]
impl CliWrapperLaunch {
    fn into_handshake(self) -> CliWrapperHandshake {
        CliWrapperHandshake {
            listener: self.listener,
            token: self.token,
            marker_path: self.marker_path,
        }
    }
}

/// Two independent confirmation channels for the CLI wrapper: the loopback
/// handshake connection and a marker file it writes next to Codey's state.
#[cfg(any(windows, target_os = "macos"))]
struct CliWrapperHandshake {
    listener: tokio::net::TcpListener,
    token: Vec<u8>,
    marker_path: PathBuf,
}

#[cfg(any(windows, target_os = "macos"))]
const CLI_WRAPPER_MARKER_DIR: &str = "cli-wrapper";
#[cfg(any(windows, target_os = "macos", test))]
const CLI_WRAPPER_MARKER_MAX_AGE: Duration = Duration::from_secs(60 * 60);

/// Removes marker files left behind by launches that never reached cleanup.
#[cfg(any(windows, target_os = "macos", test))]
fn prune_cli_wrapper_markers(
    directory: &std::path::Path,
    now: std::time::SystemTime,
    max_age: Duration,
) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten().take(1024) {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= max_age);
        if stale && std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(any(windows, target_os = "macos"))]
async fn prepare_cli_wrapper_marker(token: &str) -> PathBuf {
    let directory = codey_runtime_core::paths::default_app_state_dir().join(CLI_WRAPPER_MARKER_DIR);
    let marker_path = directory.join(format!("{token}.json"));
    let prune_directory = directory.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = std::fs::create_dir_all(&prune_directory);
        prune_cli_wrapper_markers(
            &prune_directory,
            std::time::SystemTime::now(),
            CLI_WRAPPER_MARKER_MAX_AGE,
        )
    })
    .await;
    marker_path
}

#[cfg(any(windows, test))]
const WINDOWS_CLI_RUNTIME_FILES: [&str; 4] = [
    "codex.exe",
    "codex-code-mode-host.exe",
    "codex-windows-sandbox-setup.exe",
    "codex-command-runner.exe",
];

#[cfg(any(windows, test))]
fn sha256_file(path: &std::path::Path) -> Result<String> {
    use crate::sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)
        .with_context(|| format!("读取 Codex 运行文件失败：{}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| format!("校验 Codex 运行文件失败：{}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

#[cfg(any(windows, test))]
fn copy_windows_cli_runtime_file(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<()> {
    let copy_error = match std::fs::copy(source, destination) {
        Ok(_) => return Ok(()),
        Err(error) => error,
    };

    let _ = std::fs::remove_file(destination);
    let buffered_copy = (|| -> std::io::Result<()> {
        let mut input = std::fs::File::open(source)?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(destination)?;
        std::io::copy(&mut input, &mut output)?;
        output.sync_all()
    })();
    buffered_copy.with_context(|| {
        format!(
            "复制受保护的 Codex 运行文件失败：{} -> {}（系统复制错误：{copy_error}）",
            source.display(),
            destination.display()
        )
    })
}

#[cfg(any(windows, test))]
const STAGED_RUNTIME_MANIFEST: &str = ".codey-staged.json";
#[cfg(any(windows, test))]
const STAGED_RUNTIME_MANIFEST_VERSION: u32 = 1;

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct StagedRuntimeFile {
    name: String,
    len: u64,
    source_modified_ms: Option<u64>,
    sha256: String,
}

#[cfg(any(windows, test))]
#[derive(serde::Serialize, serde::Deserialize)]
struct StagedRuntimeManifest {
    version: u32,
    files: Vec<StagedRuntimeFile>,
}

#[cfg(any(windows, test))]
struct WindowsCliRuntimeSource {
    name: &'static str,
    path: PathBuf,
    len: u64,
    modified_ms: Option<u64>,
}

#[cfg(any(windows, test))]
fn file_modified_ms(metadata: &std::fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(any(windows, test))]
fn windows_cli_runtime_sources(target: &std::path::Path) -> Result<Vec<WindowsCliRuntimeSource>> {
    let source_dir = target.parent().context("Codex CLI 路径缺少父目录")?;
    let mut sources = Vec::with_capacity(WINDOWS_CLI_RUNTIME_FILES.len());
    for name in WINDOWS_CLI_RUNTIME_FILES {
        let path = if name == "codex.exe" {
            target.to_path_buf()
        } else {
            source_dir.join(name)
        };
        let metadata = std::fs::metadata(&path)
            .with_context(|| format!("Codex 运行文件缺失：{}", path.display()))?;
        anyhow::ensure!(
            metadata.is_file(),
            "Codex 运行路径不是文件：{}",
            path.display()
        );
        sources.push(WindowsCliRuntimeSource {
            name,
            path,
            len: metadata.len(),
            modified_ms: file_modified_ms(&metadata),
        });
    }
    Ok(sources)
}

/// Windows `MoveFileEx` reports access denied when the destination directory
/// already exists, and sharing or lock violations while a scanner still has a
/// newly copied executable open. Those are the failures that leave a verified
/// staging directory unpublished.
#[cfg(any(windows, test))]
fn windows_runtime_publish_retryable(error: &std::io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(any(windows, test))]
fn remove_windows_runtime_destination(destination: &std::path::Path) -> Result<()> {
    // `exists` / `is_dir` collapse a permission error into "missing", which
    // then turns into a bare access-denied rename. Surface the real status.
    match std::fs::symlink_metadata(destination) {
        Ok(metadata) if metadata.is_dir() => {
            std::fs::remove_dir_all(destination).with_context(|| {
                format!(
                    "清理不完整的 Codex 用户运行目录失败：{}",
                    destination.display()
                )
            })
        }
        Ok(_) => std::fs::remove_file(destination).with_context(|| {
            format!(
                "清理无效的 Codex 用户运行路径失败：{}",
                destination.display()
            )
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("检查 Codex 用户运行目录失败：{}", destination.display())),
    }
}

/// Prefer the stable hash directory, then a previous fallback `{hash}-*` copy.
/// In-flight `.staging-*` directories are excluded so a concurrent publish can
/// still rename its own copy.
#[cfg(any(windows, test))]
fn find_ready_windows_runtime(
    cache_root: &std::path::Path,
    destination: &std::path::Path,
    hash_name: &str,
    sources: &[WindowsCliRuntimeSource],
) -> Option<std::path::PathBuf> {
    if staged_runtime_ready(destination, sources) {
        return Some(destination.to_path_buf());
    }
    let entries = std::fs::read_dir(cache_root).ok()?;
    let prefix = format!("{hash_name}-");
    for entry in entries.flatten().take(1024) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !name.starts_with(&prefix) {
            continue;
        }
        if staged_runtime_ready(&path, sources) {
            return Some(path);
        }
    }
    None
}

#[cfg(any(windows, test))]
fn prune_abandoned_runtime_staging(
    cache_root: &std::path::Path,
    sources: &[WindowsCliRuntimeSource],
) {
    let Ok(entries) = std::fs::read_dir(cache_root) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten().take(1024) {
        let file_name = entry.file_name();
        if !file_name
            .to_str()
            .is_some_and(|name| name.starts_with(".staging-"))
        {
            continue;
        }
        let path = entry.path();
        if staged_runtime_ready(&path, sources) {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= Duration::from_secs(60 * 60));
        if stale {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

#[cfg(windows)]
fn active_runtime_copy_keys() -> std::result::Result<HashSet<String>, String> {
    let processes = codey_runtime_core::windows_enumerate_processes()
        .map_err(|error| format!("无法检查 Codex 运行副本占用情况：{error}"))?;
    Ok(processes
        .into_iter()
        .filter_map(|process| process.executable_path)
        .filter_map(|path| path.parent().map(|parent| parent.to_path_buf()))
        .map(|path| crate::fs_util::windows_path_comparison_key(&path))
        .collect())
}

#[cfg(all(test, not(windows)))]
fn active_runtime_copy_keys() -> std::result::Result<HashSet<String>, String> {
    Ok(HashSet::new())
}

/// 保留当前副本和一个最近副本，避免每次 Codex 更新都永久增加整套运行文件。
/// 删除失败时保留目录，Windows 上正在使用的文件会自然触发删除失败。
#[cfg(any(windows, test))]
fn prune_published_runtime_copies(cache_root: &std::path::Path, current: &std::path::Path) {
    const KEEP_COUNT: usize = 2;
    let Ok(entries) = std::fs::read_dir(cache_root) else {
        return;
    };
    let mut candidates = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name();
            let name = name.to_str()?;
            if name.starts_with('.') || !staged_runtime_complete(&path) {
                return None;
            }
            let modified = std::fs::symlink_metadata(path.join(STAGED_RUNTIME_MANIFEST))
                .or_else(|_| entry.metadata())
                .ok()?
                .modified()
                .ok()?;
            Some((path, modified))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|(pa, a), (pb, b)| b.cmp(a).then_with(|| pa.cmp(pb)));

    let active_copies = match active_runtime_copy_keys() {
        Ok(active_copies) => Some(active_copies),
        Err(reason) => {
            #[cfg(not(test))]
            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                "launcher.runtime_copy_prune_process_scan_failed",
                serde_json::json!({"detail": reason}),
            );
            #[cfg(test)]
            let _ = reason;
            None
        }
    };
    let current_key = crate::fs_util::windows_path_comparison_key(current);
    let mut kept = 1usize;
    for (path, _) in candidates {
        if crate::fs_util::windows_path_comparison_key(&path) == current_key {
            continue;
        }
        let is_active = active_copies
            .as_ref()
            .is_none_or(|active| active.contains(&crate::fs_util::windows_path_comparison_key(&path)));
        if kept < KEEP_COUNT || is_active {
            kept += 1;
            continue;
        }
        let _ = std::fs::remove_dir_all(path);
    }
}

#[cfg(any(windows, test))]
fn publish_windows_staged_runtime(
    staging: &std::path::Path,
    destination: &std::path::Path,
    hash_name: &str,
    sources: &[WindowsCliRuntimeSource],
) -> Result<PathBuf> {
    const ATTEMPTS: u32 = 4;
    let mut last_error = None;
    for attempt in 1..=ATTEMPTS {
        if staged_runtime_ready(destination, sources) {
            let _ = std::fs::remove_dir_all(staging);
            return Ok(destination.join("codex.exe"));
        }
        if let Err(error) = remove_windows_runtime_destination(destination) {
            last_error = Some(error);
        }
        match std::fs::rename(staging, destination) {
            Ok(()) => return Ok(destination.join("codex.exe")),
            Err(error) => {
                if staged_runtime_ready(destination, sources) {
                    let _ = std::fs::remove_dir_all(staging);
                    return Ok(destination.join("codex.exe"));
                }
                let retryable = windows_runtime_publish_retryable(&error);
                let publish_error = anyhow::Error::from(error).context(format!(
                    "启用 Codex 用户运行目录失败：{}",
                    destination.display()
                ));
                // Keep the cleanup failure in the chain. A locked or unreadable
                // directory is why the rename was attempted against an occupant.
                last_error = Some(match last_error.take() {
                    Some(remove_error) => publish_error.context(format!("{remove_error:#}")),
                    None => publish_error,
                });
                if retryable && attempt < ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(50 * u64::from(attempt)));
                    continue;
                }
                break;
            }
        }
    }

    // The canonical directory can be locked by a running copy or an ACL that
    // hides it from `metadata`. The staging tree is already verified, so launch
    // from a sibling instead of dropping every runtime constraint.
    if staged_runtime_ready(staging, sources) {
        let suffix = crate::uuid::Uuid::new_v4().simple().to_string();
        let fallback = destination.with_file_name(format!("{hash_name}-{}", &suffix[..8]));
        let runtime_dir = if std::fs::rename(staging, &fallback).is_ok() {
            fallback
        } else {
            staging.to_path_buf()
        };
        #[cfg(not(test))]
        {
            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                "launcher.windows_runtime_publish_fallback",
                serde_json::json!({
                    "destination": destination,
                    "runtimeDir": runtime_dir,
                    "detail": last_error
                        .as_ref()
                        .map(|error| format!("{error:#}"))
                        .unwrap_or_default(),
                }),
            );
        }
        return Ok(runtime_dir.join("codex.exe"));
    }

    Err(last_error.unwrap_or_else(|| {
        anyhow::anyhow!(
            "启用 Codex 用户运行目录失败：{}。请退出 Codex 后删除该目录并重新启动",
            destination.display()
        )
    }))
}

/// A staged directory is reusable when its manifest still describes the current
/// package files and every copy has the recorded size. Store packages are
/// immutable per version, so size and modification time identify the sources
/// without re-hashing several hundred megabytes on every launch; content is
/// verified once, when the copy is made.
#[cfg(any(windows, test))]
fn read_staged_runtime_manifest(destination: &std::path::Path) -> Option<StagedRuntimeManifest> {
    let bytes = std::fs::read(destination.join(STAGED_RUNTIME_MANIFEST)).ok()?;
    serde_json::from_slice::<StagedRuntimeManifest>(&bytes).ok()
}

#[cfg(any(windows, test))]
fn staged_runtime_complete(destination: &std::path::Path) -> bool {
    let Some(manifest) = read_staged_runtime_manifest(destination) else {
        return false;
    };
    manifest.version == STAGED_RUNTIME_MANIFEST_VERSION
        && manifest.files.len() == WINDOWS_CLI_RUNTIME_FILES.len()
        && WINDOWS_CLI_RUNTIME_FILES.iter().all(|name| {
            manifest
                .files
                .iter()
                .find(|file| file.name == *name)
                .is_some_and(|file| {
                    std::fs::symlink_metadata(destination.join(name))
                        .is_ok_and(|metadata| metadata.is_file() && metadata.len() == file.len)
                })
        })
}

#[cfg(any(windows, test))]
fn staged_runtime_ready(
    destination: &std::path::Path,
    sources: &[WindowsCliRuntimeSource],
) -> bool {
    let Some(manifest) = read_staged_runtime_manifest(destination) else {
        return false;
    };
    if manifest.version != STAGED_RUNTIME_MANIFEST_VERSION || manifest.files.len() != sources.len()
    {
        return false;
    }
    sources.iter().all(|source| {
        let recorded = manifest.files.iter().any(|file| {
            file.name == source.name
                && file.len == source.len
                && file.source_modified_ms == source.modified_ms
        });
        recorded
            && std::fs::metadata(destination.join(source.name))
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() == source.len)
    })
}

#[cfg(any(windows, test))]
fn stage_windows_cli_runtime(
    target: &std::path::Path,
    local_app_data: &std::path::Path,
) -> Result<PathBuf> {
    use crate::sha2::{Digest, Sha256};

    let sources = windows_cli_runtime_sources(target)?;
    let mut cache_hasher = Sha256::new();
    for source in &sources {
        cache_hasher.update(source.name.as_bytes());
        cache_hasher.update([0]);
        cache_hasher.update(source.len.to_le_bytes());
        cache_hasher.update([0]);
        cache_hasher.update(source.modified_ms.unwrap_or(0).to_le_bytes());
        cache_hasher.update([0]);
    }
    let cache_hash = format!("{:x}", cache_hasher.finalize());
    let hash_name = &cache_hash[..16];
    // Codex 会清理自身 bin 中的旧哈希目录，Codey 的运行副本必须独立存放。
    let cache_root = local_app_data.join("Codey").join("codex-runtime");
    let destination = cache_root.join(hash_name);
    if let Some(ready) = find_ready_windows_runtime(&cache_root, &destination, hash_name, &sources)
    {
        prune_published_runtime_copies(&cache_root, &ready);
        return Ok(ready.join("codex.exe"));
    }

    // Slow path: a new Codex build or a damaged copy. Hash, copy, verify, then
    // publish the directory atomically together with its manifest.
    let mut files = Vec::with_capacity(sources.len());
    for source in &sources {
        files.push(StagedRuntimeFile {
            name: source.name.to_string(),
            len: source.len,
            source_modified_ms: source.modified_ms,
            sha256: sha256_file(&source.path)?,
        });
    }
    std::fs::create_dir_all(&cache_root)
        .with_context(|| format!("创建 Codex 用户运行目录失败：{}", cache_root.display()))?;
    prune_abandoned_runtime_staging(&cache_root, &sources);

    let staging = cache_root.join(format!(
        ".staging-{hash_name}-{}",
        crate::uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir(&staging)
        .with_context(|| format!("创建 Codex 运行暂存目录失败：{}", staging.display()))?;
    let result = (|| -> Result<PathBuf> {
        for (source, file) in sources.iter().zip(&files) {
            let staged = staging.join(source.name);
            copy_windows_cli_runtime_file(&source.path, &staged)?;
            anyhow::ensure!(
                sha256_file(&staged)? == file.sha256,
                "Codex 运行文件复制校验失败：{}",
                staged.display()
            );
        }
        let manifest = StagedRuntimeManifest {
            version: STAGED_RUNTIME_MANIFEST_VERSION,
            files: files.clone(),
        };
        std::fs::write(
            staging.join(STAGED_RUNTIME_MANIFEST),
            serde_json::to_vec(&manifest)?,
        )
        .with_context(|| format!("写入 Codex 运行目录清单失败：{}", staging.display()))?;
        publish_windows_staged_runtime(&staging, &destination, hash_name, &sources)
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    if let Ok(codex_path) = &result
        && let Some(runtime_dir) = codex_path.parent()
    {
        prune_published_runtime_copies(&cache_root, runtime_dir);
    }
    result
}

#[cfg(any(windows, test))]
fn windows_local_app_data(value: Option<std::ffi::OsString>) -> Result<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        // 浏览器辅助进程可能过滤 LOCALAPPDATA；Windows 已知文件夹查询不依赖该变量。
        .or_else(|| {
            crate::directories::BaseDirs::new().map(|dirs| dirs.data_local_dir().to_path_buf())
        })
        .context("无法定位 Windows 本地应用数据目录，无法准备 Codex 用户运行目录")
}

#[cfg(any(windows, test))]
pub(crate) fn windows_cli_wrapper_target(app_dir: &std::path::Path) -> Result<PathBuf> {
    let target =
        codey_runtime_core::app_paths::codex_runtime_executable(app_dir).ok_or_else(|| {
            anyhow::anyhow!(
                "{}",
                codey_runtime_core::app_paths::codex_runtime_executable_missing(app_dir)
            )
        })?;
    windows_cli_wrapper_target_from_source(app_dir, &target)
}

#[cfg(any(windows, test))]
fn windows_cli_wrapper_target_from_source(
    app_dir: &std::path::Path,
    target: &std::path::Path,
) -> Result<PathBuf> {
    if codey_runtime_core::app_paths::packaged_app_user_model_id(app_dir).is_none() {
        return Ok(target.to_path_buf());
    }
    let local_app_data = windows_local_app_data(std::env::var_os("LOCALAPPDATA"))?;
    stage_windows_cli_runtime(target, &local_app_data)
}

#[cfg(any(windows, target_os = "macos"))]
async fn prepare_cli_wrapper(
    app_dir: &std::path::Path,
    subagent_gate_active: bool,
    runtime_config_overrides: &[String],
    misc_model: Option<&str>,
    native_resume_url: Option<&str>,
) -> Result<CliWrapperLaunch> {
    let codey = std::env::current_exe().context("定位 Codey 兼容执行器失败")?;
    let source =
        codey_runtime_core::app_paths::codex_runtime_executable(app_dir).ok_or_else(|| {
            anyhow::anyhow!(
                "{}",
                codey_runtime_core::app_paths::codex_runtime_executable_missing(app_dir)
            )
        })?;
    #[cfg(windows)]
    let target = {
        let app_dir = app_dir.to_path_buf();
        let source = source.clone();
        tokio::task::spawn_blocking(move || {
            windows_cli_wrapper_target_from_source(&app_dir, &source)
        })
        .await
        .context("准备 Windows Codex 用户运行文件的任务异常退出")??
    };
    #[cfg(target_os = "macos")]
    let target = source.clone();
    validate_code_mode_host(&target)?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .context("创建 Codex CLI 兼容校验端口失败")?;
    let port = listener.local_addr()?.port();
    let token = crate::uuid::Uuid::new_v4().to_string();
    let marker_path = prepare_cli_wrapper_marker(&token).await;
    let overrides = serde_json::to_string(runtime_config_overrides)
        .context("序列化 Codex CLI 兼容运行时配置失败")?;
    let mut environment = vec![
        (
            crate::codex_startup_patch::CLI_WRAPPER_TARGET_ENV.to_string(),
            target.to_string_lossy().to_string(),
        ),
        (
            crate::codex_startup_patch::CLI_WRAPPER_SOURCE_ENV.to_string(),
            source.to_string_lossy().to_string(),
        ),
        (
            crate::codex_startup_patch::CLI_WRAPPER_OVERRIDES_ENV.to_string(),
            overrides,
        ),
        (
            crate::codex_startup_patch::CLI_WRAPPER_MISC_MODEL_ENV.to_string(),
            misc_model.unwrap_or_default().to_string(),
        ),
        (
            crate::codex_startup_patch::CLI_WRAPPER_SUBAGENT_ENV.to_string(),
            u8::from(subagent_gate_active).to_string(),
        ),
        (
            crate::codex_startup_patch::CLI_WRAPPER_PORT_ENV.to_string(),
            port.to_string(),
        ),
        (
            crate::codex_startup_patch::CLI_WRAPPER_TOKEN_ENV.to_string(),
            token.clone(),
        ),
        (
            crate::codex_startup_patch::CLI_WRAPPER_MARKER_ENV.to_string(),
            marker_path.to_string_lossy().to_string(),
        ),
    ];
    #[cfg(windows)]
    crate::desktop_evidence::pipe::prepare(
        &mut environment,
        crate::codex_startup_patch::local_router_runtime_enabled(runtime_config_overrides),
    )
    .await;
    if let Some(url) = native_resume_url {
        environment.push((
            crate::codex_startup_patch::CLI_WRAPPER_NATIVE_RESUME_URL_ENV.to_string(),
            url.to_string(),
        ));
    }
    let misc_model_owned = misc_model.map(str::to_owned);
    let startup_catalog = crate::codex_startup_patch::runtime_override_string(
        runtime_config_overrides,
        "model_catalog_json",
    );
    let (misc_model_result, snapshot_error, catalog_pointer_result) =
        tokio::task::spawn_blocking(move || {
            let misc =
                crate::codex_startup_patch::write_runtime_misc_model(misc_model_owned.as_deref());
            let active_path = crate::codex_startup_patch::runtime_active_model_catalog_json_path();
            let mut snapshot_error = None;
            let pointer_target = match startup_catalog.as_deref() {
                Some(source_path) => match std::fs::read(source_path)
                    .with_context(|| format!("读取启动模型目录失败：{source_path}"))
                    .and_then(|bytes| {
                        crate::fs_util::atomic_write_private_with_parent(&active_path, &bytes)
                            .map(|_| active_path.clone())
                    }) {
                    Ok(path) => Some(path),
                    Err(error) => {
                        let _ = crate::fs_util::remove_file_if_exists(&active_path);
                        snapshot_error = Some(format!("{error:#}"));
                        Some(std::path::PathBuf::from(source_path))
                    }
                },
                None => {
                    let _ = crate::fs_util::remove_file_if_exists(&active_path);
                    None
                }
            };
            let pointer = crate::codex_startup_patch::write_runtime_model_catalog_pointer(
                pointer_target.as_deref(),
                false,
            );
            (misc, snapshot_error, pointer)
        })
        .await
        .context("写入运行时包装器状态文件的任务异常退出")?;
    match misc_model_result {
        Ok(misc_model_path) => {
            environment.push((
                crate::codex_startup_patch::CLI_WRAPPER_MISC_MODEL_FILE_ENV.to_string(),
                misc_model_path.to_string_lossy().to_string(),
            ));
        }
        Err(error) => {
            error_log::record_failure(
                "patch_failed",
                "write_runtime_misc_model",
                format!("{error:#}"),
                serde_json::json!({}),
            );
        }
    }
    if let Some(error) = snapshot_error {
        error_log::record_failure(
            "patch_failed",
            "snapshot_startup_model_catalog",
            error,
            serde_json::json!({}),
        );
    }
    match catalog_pointer_result {
        Ok(catalog_pointer_path) => {
            environment.push((
                crate::codex_startup_patch::CLI_WRAPPER_MODEL_CATALOG_FILE_ENV.to_string(),
                catalog_pointer_path.to_string_lossy().to_string(),
            ));
        }
        Err(error) => {
            error_log::record_failure(
                "patch_failed",
                "write_runtime_model_catalog_pointer",
                format!("{error:#}"),
                serde_json::json!({}),
            );
        }
    }
    let input_relay_required = crate::codex_startup_patch::app_server_input_relay_required(
        runtime_config_overrides,
        misc_model,
    );
    if input_relay_required {
        environment.extend(local_router_proxy_bypass_environment(
            runtime_config_overrides,
            std::env::var("NO_PROXY").ok().as_deref(),
            std::env::var("no_proxy").ok().as_deref(),
        ));
    }
    #[cfg(windows)]
    let wrapper = codey;
    #[cfg(target_os = "macos")]
    let wrapper = {
        let path = crate::config::default_config_path().with_file_name("codex-cli-wrapper");
        // The wrapper write fsyncs; keep it off the two-worker async runtime.
        let write_path = path.clone();
        let write_codey = codey.clone();
        let write_environment = environment.clone();
        tokio::task::spawn_blocking(move || {
            write_macos_cli_wrapper(&write_path, &write_codey, &write_environment)
        })
        .await
        .context("写入 macOS Codex CLI 兼容入口的任务异常退出")??;
        path
    };
    set_desktop_cli_environment(&mut environment, &wrapper, input_relay_required);
    Ok(CliWrapperLaunch {
        listener,
        token: token.into_bytes(),
        marker_path,
        environment,
    })
}

#[cfg(any(windows, target_os = "macos"))]
fn set_desktop_cli_environment(
    environment: &mut Vec<(String, String)>,
    wrapper: &std::path::Path,
    input_relay_required: bool,
) {
    let wrapper = wrapper.to_string_lossy();
    environment.insert(0, ("CODEX_CLI_PATH".into(), wrapper.to_string()));
    if input_relay_required {
        // CODEX_CLI_PATH 已让本机服务跳过共享守护进程。清空本机 WebSocket 覆盖即可，
        // 全局强制 CLI 会让 durable 云端连接也启动本机服务，争用同一会话的写入锁。
        environment.extend([
            ("CODEX_APP_SERVER_FORCE_CLI".into(), "0".into()),
            ("CODEX_APP_SERVER_WS_URL".into(), String::new()),
            (
                crate::codex_startup_patch::CLI_WRAPPER_STDIN_RELAY_ENV.into(),
                wrapper.into_owned(),
            ),
        ]);
    }
}

/// Local routing terminates at Codey's loopback listener. Keep that hop out of
/// the user's system proxy while preserving every existing bypass rule. Windows
/// treats environment keys case-insensitively, so it receives one canonical key.
#[cfg(any(windows, target_os = "macos"))]
fn local_router_proxy_bypass_environment(
    runtime_config_overrides: &[String],
    no_proxy: Option<&str>,
    lowercase_no_proxy: Option<&str>,
) -> Vec<(String, String)> {
    if !crate::codex_startup_patch::local_router_runtime_enabled(runtime_config_overrides) {
        return Vec::new();
    }
    #[cfg(windows)]
    {
        vec![(
            "NO_PROXY".to_string(),
            crate::launch_proxy::merge_loopback_no_proxy(no_proxy.or(lowercase_no_proxy)),
        )]
    }
    #[cfg(target_os = "macos")]
    {
        vec![
            (
                "NO_PROXY".to_string(),
                crate::launch_proxy::merge_loopback_no_proxy(no_proxy),
            ),
            (
                "no_proxy".to_string(),
                crate::launch_proxy::merge_loopback_no_proxy(lowercase_no_proxy.or(no_proxy)),
            ),
        ]
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (no_proxy, lowercase_no_proxy);
        Vec::new()
    }
}

#[cfg(any(windows, target_os = "macos", test))]
fn validate_code_mode_host(target: &std::path::Path) -> Result<()> {
    // Codex Desktop enables features.code_mode_host in its app-server arguments.
    let host = target.with_file_name(if cfg!(windows) {
        "codex-code-mode-host.exe"
    } else {
        "codex-code-mode-host"
    });
    let metadata = std::fs::metadata(&host).with_context(|| {
        format!(
            "Codex code-mode 宿主不可用：{}；请修复或更新 Codex 安装后，通过 Codey 重新启动",
            host.display()
        )
    })?;
    anyhow::ensure!(
        metadata.is_file(),
        "Codex code-mode 宿主路径不是文件：{}",
        host.display()
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn write_macos_cli_wrapper(
    path: &std::path::Path,
    codey: &std::path::Path,
    environment: &[(String, String)],
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    fn quote(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }

    let mut script = String::from("#!/bin/sh\n");
    for (name, value) in environment {
        script.push_str(&format!("export {name}={}\n", quote(value)));
    }
    script.push_str(&format!(
        "exec {} \"$@\"\n",
        quote(&codey.to_string_lossy())
    ));
    crate::fs_util::atomic_write_private_with_parent(path, script.as_bytes())
        .with_context(|| format!("写入 macOS Codex CLI 兼容入口失败：{}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("设置 macOS Codex CLI 兼容入口权限失败：{}", path.display()))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn add_macos_launch_environment(
    command: &mut Vec<String>,
    environment: &[(String, String)],
) -> Result<()> {
    let args_index = command
        .iter()
        .position(|argument| argument == "--args")
        .ok_or_else(|| anyhow::anyhow!("macOS Codex 启动命令缺少 --args"))?;
    command.splice(
        args_index..args_index,
        environment
            .iter()
            .flat_map(|(name, value)| ["--env".to_string(), format!("{name}={value}")]),
    );
    Ok(())
}

#[cfg(any(windows, test))]
fn startup_error_allows_retry(error: &anyhow::Error) -> bool {
    #[cfg(any(windows, test))]
    if error.is::<WindowsPackageChanged>() {
        return true;
    }
    if let Some(failure) = error.downcast_ref::<crate::codex_startup_patch::CliWrapperFailure>() {
        return failure.retryable;
    }
    #[cfg(windows)]
    if let Some(error) = error.downcast_ref::<windows::core::Error>() {
        // Store activation reports HRESULTs rather than std::io::Error.
        return error.code() == windows::Win32::Foundation::E_APPLICATION_ACTIVATION_TIMED_OUT
            || [32, 33, 1460]
                .into_iter()
                .any(|code| error.code() == windows::core::HRESULT::from_win32(code));
    }
    error.is::<tokio::time::error::Elapsed>()
        || error.is::<crate::codex_startup_patch::StartupProcessExited>()
        || error
            .downcast_ref::<std::io::Error>()
            .is_some_and(crate::codex_startup_patch::is_retryable_startup_io_error)
}

#[cfg(any(windows, test))]
fn should_retry_startup(error: &anyhow::Error, attempt: u32) -> bool {
    attempt < 2 && startup_error_allows_retry(error)
}

/// Launches Codex with no compatibility entry at all. Only allowed when the
/// launch carries no runtime constraints; otherwise the caller must stop.
#[cfg(windows)]
async fn launch_windows_codex_without_compatibility(
    app_dir: &std::path::Path,
    debug_port: u16,
    runtime_arguments: &[String],
    runtime_config_overrides: &[String],
    compatibility_required: bool,
    launch_proxy_environment: Option<&[(String, String)]>,
    startup_error: String,
) -> Result<SpawnedCodex> {
    if !runtime_config_overrides.is_empty() {
        return Err(recovery::recoverable(format!(
            "Codex 启动兼容入口不可用，无法应用 app-server 运行时覆盖；Codey 集成未启用：{startup_error}"
        )));
    }
    if compatibility_required {
        return Err(recovery::recoverable(format!(
            "Codex 启动兼容入口不可用；Codey 集成未启用：{startup_error}"
        )));
    }
    let (mut spawned, _) = spawn_windows_codex(
        app_dir,
        debug_port,
        runtime_arguments,
        launch_proxy_environment.unwrap_or(&[]),
        launch_proxy_environment.is_some(),
    )
    .await
    .with_context(|| format!("Codex 启动设置未能应用，且启动失败：{startup_error}"))?;
    spawned.performance_status = "degraded".to_string();
    spawned.performance_detail =
        "Codex 已启动，但部分启动设置未能应用；页面功能以检测结果为准，下次启动将重试".to_string();
    error_log::record_failure(
        "patch_degraded",
        "start_without_startup_patch",
        startup_error,
        serde_json::json!({
            "platform": "windows",
            "processId": spawned.process_id,
        }),
    );
    Ok(spawned)
}

#[cfg(any(windows, target_os = "macos"))]
async fn spawned_codex_alive(spawned: &mut SpawnedCodex) -> Result<bool> {
    #[cfg(windows)]
    if let Some(process) = &mut spawned.startup_process {
        let alive = process.refresh()?;
        spawned.process_id = Some(process.process_id());
        if let Some(child) = spawned.child.as_mut()
            && child
                .try_wait()
                .context("回收 Windows Codex 启动入口失败")?
                .is_some()
        {
            spawned.child.take();
        }
        return Ok(alive);
    }
    if let Some(child) = spawned.child.as_mut() {
        return child
            .try_wait()
            .map(|status| status.is_none())
            .context("检测 Codex 子进程状态失败");
    }
    #[cfg(windows)]
    if let Some(process_id) = spawned.process_id {
        // If opening the activation handle failed, keep the conservative PID probe.
        return codey_runtime_core::windows_process_is_running(process_id);
    }
    Ok(true)
}

#[cfg(any(windows, target_os = "macos", test))]
fn process_probe_confirms_exit(probe: Result<bool>, process_id: Option<u32>) -> bool {
    match probe {
        Ok(running) => !running,
        Err(error) => {
            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                "launcher.process_probe_failed",
                serde_json::json!({ "processId": process_id, "detail": format!("{error:#}") }),
            );
            false
        }
    }
}

/// Resolves once the launched process is gone; never resolves without one.
#[cfg(any(windows, target_os = "macos"))]
async fn startup_process_exited(
    spawned: Option<&mut SpawnedCodex>,
) -> crate::codex_startup_patch::StartupProcessExited {
    let Some(spawned) = spawned else {
        return std::future::pending().await;
    };
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.tick().await;
    loop {
        interval.tick().await;
        if process_probe_confirms_exit(spawned_codex_alive(spawned).await, spawned.process_id) {
            let exit_code = spawned.child.as_mut().and_then(|child| {
                child
                    .try_wait()
                    .ok()
                    .flatten()
                    .and_then(|status| status.code())
                    .map(|code| code as u32)
            });
            #[cfg(windows)]
            let exit_code = exit_code.or_else(|| {
                spawned
                    .startup_process
                    .as_ref()
                    .and_then(|process| process.exit_code().ok().flatten())
            });
            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                "launcher.startup_process_exited",
                serde_json::json!({
                    "processId": spawned.process_id,
                    "exitCode": exit_code,
                    "exitCodeHex": exit_code.map(|code| format!("0x{code:08X}")),
                }),
            );
            return crate::codex_startup_patch::StartupProcessExited {
                process_id: spawned.process_id,
                exit_code,
            };
        }
    }
}

/// 等待 CLI 包装器确认：启动期间进程退出会立即结束等待，
/// 避免把整段就绪预算耗在已退出的进程上。
#[cfg(any(windows, target_os = "macos"))]
async fn confirm_cli_wrapper_startup(
    handshake: CliWrapperHandshake,
    deadline: tokio::time::Instant,
    spawned: Option<&mut SpawnedCodex>,
) -> Result<()> {
    let exited = startup_process_exited(spawned);
    let ready = wait_for_cli_wrapper(handshake, deadline);
    tokio::select! {
        exited = exited => Err(exited.into()),
        result = ready => result,
    }
}

/// Polls the wrapper's marker file. Resolves on an executed or failed record;
/// keeps waiting while the file is missing or still says launching.
#[cfg(any(windows, target_os = "macos"))]
async fn watch_cli_wrapper_marker(path: &std::path::Path, poll_interval: Duration) -> Result<()> {
    use crate::codex_startup_patch::{CliWrapperFailure, CliWrapperMarker, CliWrapperMarkerStatus};

    let mut interval = tokio::time::interval(poll_interval);
    let mut launching_logged = false;
    let mut invalid_logged = false;
    loop {
        interval.tick().await;
        match CliWrapperMarker::read(path) {
            Ok(None) => {}
            Ok(Some(marker)) => match marker.status {
                CliWrapperMarkerStatus::Launching => {
                    if !launching_logged {
                        launching_logged = true;
                        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                            "launcher.cli_wrapper_marker_seen",
                            serde_json::json!({ "wrapperPid": marker.pid }),
                        );
                    }
                }
                CliWrapperMarkerStatus::Executed => {
                    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                        "launcher.cli_wrapper_marker_confirmed",
                        serde_json::json!({ "wrapperPid": marker.pid }),
                    );
                    return Ok(());
                }
                CliWrapperMarkerStatus::Failed => {
                    return Err(CliWrapperFailure {
                        message: marker.message.unwrap_or_else(|| {
                            "目标程序未能执行，记录文件未包含失败详情".to_string()
                        }),
                        retryable: marker.retryable.unwrap_or(false),
                    }
                    .into());
                }
            },
            Err(error) => {
                if !invalid_logged {
                    invalid_logged = true;
                    error_log::record_failure(
                        "compatibility_fallback",
                        "read_cli_wrapper_marker",
                        format!("{error:#}"),
                        serde_json::json!({ "marker": path }),
                    );
                }
            }
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
async fn wait_for_cli_wrapper(
    handshake: CliWrapperHandshake,
    deadline: tokio::time::Instant,
) -> Result<()> {
    wait_for_cli_wrapper_with_timings(
        handshake,
        deadline,
        Duration::from_millis(750),
        Duration::from_millis(250),
    )
    .await
}

#[cfg(any(windows, target_os = "macos"))]
async fn wait_for_cli_wrapper_with_timings(
    handshake: CliWrapperHandshake,
    deadline: tokio::time::Instant,
    read_timeout: Duration,
    marker_poll_interval: Duration,
) -> Result<()> {
    use crate::codex_startup_patch::{CliWrapperFailure, MAX_CLI_WRAPPER_FAILURE_BYTES};
    use tokio::io::AsyncReadExt;

    let CliWrapperHandshake {
        listener,
        token: expected_token,
        marker_path,
    } = handshake;
    let mut authenticated = false;
    let result = tokio::time::timeout_at(deadline, async {
        let accept_handshake = async {
            loop {
                let (mut stream, _) = listener.accept().await?;
                let mut received = vec![0; expected_token.len()];
                if tokio::time::timeout(read_timeout, stream.read_exact(&mut received))
                    .await
                    .is_ok_and(|result| result.is_ok())
                    && received == expected_token
                {
                    authenticated = true;
                    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                        "launcher.cli_wrapper_authenticated",
                        serde_json::json!({ "remainingBudgetMs": deadline.saturating_duration_since(tokio::time::Instant::now()).as_millis() }),
                    );
                    // 令牌只证明包装器已进入启动流程，创建目标进程仍共享外层截止时间。
                    let mut status = [0];
                    let end = stream
                        .read(&mut status)
                        .await
                        .context("读取 Codex CLI 执行确认失败")?;
                    if end == 0 {
                        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                            "launcher.cli_wrapper_exec_confirmed", serde_json::json!({}),
                        );
                        return Ok::<_, anyhow::Error>(());
                    }
                    let mut body = Vec::new();
                    let payload = tokio::time::timeout(
                        read_timeout,
                        stream
                            .take((MAX_CLI_WRAPPER_FAILURE_BYTES + 1) as u64)
                            .read_to_end(&mut body),
                    )
                    .await;
                    let failure = if status[0] == b'!'
                        && payload.is_ok_and(|result| result.is_ok())
                        && body.len() <= MAX_CLI_WRAPPER_FAILURE_BYTES
                    {
                        serde_json::from_slice::<CliWrapperFailure>(&body).ok()
                    } else {
                        None
                    }
                    .unwrap_or_else(|| CliWrapperFailure {
                        message: "目标程序未能执行，未收到完整的失败详情".to_string(),
                        retryable: false,
                    });
                    return Err(failure.into());
                }
            }
        };
        let marker = watch_cli_wrapper_marker(&marker_path, marker_poll_interval);
        tokio::select! {
            result = accept_handshake => result,
            result = marker => result,
        }
    })
    .await;
    let _ = std::fs::remove_file(&marker_path);
    result.with_context(|| {
        if authenticated {
            "Codex CLI 包装器已连接，但等待目标程序执行确认超时"
        } else {
            "等待 Codex CLI 兼容执行器超时：未收到有效的包装器握手，也没有执行记录"
        }
    })?
}

pub(super) async fn reap_owned_child_before_exit(child: &Mutex<Option<Child>>) -> Result<()> {
    let mut slot = child.lock().await;
    let Some(child) = slot.as_mut() else {
        return Ok(());
    };
    let process_id = child.id();
    if child
        .try_wait()
        .context("检查直属 Codex 子进程失败")?
        .is_none()
    {
        // 使用持有的 Child，不依赖可能失效的进程快照，也不扩大终止范围。
        child.start_kill().context("终止直属 Codex 子进程失败")?;
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .with_context(|| format!("等待直属 Codex 子进程退出超时：{process_id:?}"))?
            .context("回收直属 Codex 子进程失败")?;
    }
    slot.take();
    Ok(())
}

pub(super) async fn reap_child_after_cleanup(mut child: Child, operation: &'static str) {
    let process_id = child.id();
    let needs_kill = match tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
        Ok(Ok(_)) => false,
        Ok(Err(error)) => {
            error_log::record_failure(
                "cleanup_failed",
                operation,
                error.to_string(),
                serde_json::json!({
                    "processId": process_id,
                    "phase": "wait",
                }),
            );
            true
        }
        Err(_) => true,
    };
    if !needs_kill {
        return;
    }
    if let Err(error) = child.kill().await {
        error_log::record_failure(
            "cleanup_failed",
            operation,
            error.to_string(),
            serde_json::json!({
                "processId": process_id,
                "phase": "kill",
            }),
        );
    }
    if let Err(error) = child.wait().await {
        error_log::record_failure(
            "cleanup_failed",
            operation,
            error.to_string(),
            serde_json::json!({
                "processId": process_id,
                "phase": "wait_after_kill",
            }),
        );
    }
}

pub(super) fn gpu_launch_arguments(
    gpu_launch_mode: GpuLaunchMode,
    enabled_for_platform: bool,
) -> Vec<String> {
    if !enabled_for_platform {
        return Vec::new();
    }

    match gpu_launch_mode {
        GpuLaunchMode::Off => Vec::new(),
        GpuLaunchMode::DisableGpu => vec![DISABLE_GPU_ARGUMENT.to_string()],
        GpuLaunchMode::DisableGpuRasterization => {
            vec![DISABLE_GPU_RASTERIZATION_ARGUMENT.to_string()]
        }
    }
}

pub(super) fn codex_runtime_arguments(
    gpu_launch_mode: GpuLaunchMode,
    gpu_arguments_enabled_for_platform: bool,
    disable_background_ecoqos: bool,
) -> Vec<String> {
    let mut arguments = Vec::new();
    if disable_background_ecoqos {
        // Chromium marks backgrounded renderer processes as EcoQoS on Windows
        // 11. During Codex startup that can throttle the renderer which owns the
        // app:// module patch and CDP bridge, so keep the controlled process tree
        // on the normal scheduler policy.
        arguments.push(DISABLE_BACKGROUND_ECOQOS_ARGUMENT.to_string());
    }
    arguments.extend(gpu_launch_arguments(
        gpu_launch_mode,
        gpu_arguments_enabled_for_platform,
    ));
    arguments
}

pub(super) async fn prepare_codex_for_launch(app_dir: &std::path::Path) -> Result<()> {
    // Startup patches must be applied before the Codex main process starts.
    // If the configured app is already running, stop its process tree and
    // relaunch it under Codey instead of leaving the user to quit it manually.
    #[cfg(windows)]
    {
        // A different installation may own the shared single-instance lock.
        // The helper refuses that conflict before stopping the selected app.
        let stopped = stop_running_windows_codex_instances(app_dir)
            .await
            .context("停止正在运行的 Codex 失败")?;
        if !stopped.is_empty() {
            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                "launcher.windows_codex_instances_stopped",
                serde_json::json!({ "phase": "prepare_codex_for_launch", "count": stopped.len() }),
            );
        }
    }
    #[cfg(not(windows))]
    let _ = app_dir;
    #[cfg(target_os = "macos")]
    stop_running_macos_codex(app_dir)
        .await
        .context("停止正在运行的 Codex 失败")?;
    Ok(())
}

#[cfg(not(windows))]
fn spawn_command(command: Vec<String>, environment: &[(String, String)]) -> Result<SpawnedCodex> {
    let executable = command
        .first()
        .ok_or_else(|| anyhow::anyhow!("Codex 启动命令为空"))?;
    let mut child_command = Command::new(executable);
    child_command.args(&command[1..]);
    child_command.envs(environment.iter().cloned());
    #[cfg(unix)]
    child_command.process_group(0);
    let child = child_command
        .spawn()
        .with_context(|| format!("启动 Codex 失败：{executable}"))?;
    let process_id = child.id();
    Ok(SpawnedCodex {
        child: Some(child),
        process_id,
        #[cfg(unix)]
        unix_processes: UnixCodexProcesses::for_child(process_id),
        performance_status: String::new(),
        performance_detail: String::new(),
        startup_injection_mode: String::new(),
    })
}

#[cfg(test)]
mod cli_wrapper_tests {
    use super::*;

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn desktop_relay_keeps_the_durable_host_on_its_own_websocket() {
        let wrapper = std::path::Path::new("codey-wrapper");
        let mut environment = Vec::new();
        set_desktop_cli_environment(&mut environment, wrapper, true);
        let vars = std::collections::HashMap::<_, _>::from_iter(environment);
        assert_eq!(vars["CODEX_CLI_PATH"], "codey-wrapper");
        assert_eq!(
            vars[crate::codex_startup_patch::CLI_WRAPPER_STDIN_RELAY_ENV],
            vars["CODEX_CLI_PATH"]
        );
        assert_eq!(vars["CODEX_APP_SERVER_FORCE_CLI"], "0");
        assert_eq!(vars["CODEX_APP_SERVER_WS_URL"], "");

        let mut direct = Vec::new();
        set_desktop_cli_environment(&mut direct, wrapper, false);
        assert_eq!(direct, [("CODEX_CLI_PATH".into(), "codey-wrapper".into())]);
    }

    #[cfg(windows)]
    #[test]
    fn local_router_proxy_bypass_merges_loopback_entries_without_changing_direct_mode() {
        let inherited = Some("corp.internal,127.0.0.1");
        let router = vec!["model_provider=codey_router".to_string()];
        let direct = vec!["model_provider=openai".to_string()];

        let enabled = local_router_proxy_bypass_environment(&router, inherited, None);
        assert_eq!(
            enabled.len(),
            1,
            "Windows must not receive case-conflicting proxy variables"
        );
        assert_eq!(enabled[0].0, "NO_PROXY");
        assert_eq!(enabled[0].1, "corp.internal,127.0.0.1,localhost,::1");
        assert!(local_router_proxy_bypass_environment(&direct, inherited, None).is_empty());
    }

    // 【自动化测试】启动 - 查询失败不报告退出，真实退出仍立即识别
    #[test]
    fn process_probe_requires_confirmed_exit() {
        assert!(!process_probe_confirms_exit(Ok(true), Some(7)));
        assert!(!process_probe_confirms_exit(
            Err(anyhow::anyhow!("access denied")),
            Some(7)
        ));
        assert!(process_probe_confirms_exit(Ok(false), Some(7)));
    }

    #[test]
    fn activation_failure_retries_only_after_both_cleanup_steps_succeed() {
        for (process_stopped, environment_cleared) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let cleanup = |ok| {
                if ok {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("cleanup failed"))
                }
            };
            let error = startup_activation_error_after_cleanup(
                std::io::Error::new(std::io::ErrorKind::TimedOut, "activation timed out").into(),
                cleanup(process_stopped),
                cleanup(environment_cleared),
            );
            assert_eq!(
                should_retry_startup(&error, 1),
                process_stopped && environment_cleared
            );
            assert!(!should_retry_startup(&error, 2));
            assert!(format!("{error:#}").contains("activation timed out"));
        }
    }

    #[cfg(windows)]
    #[test]
    fn store_hresult_retry_classification_preserves_permanent_failures() {
        for (code, retryable) in [
            (32, true),
            (33, true),
            (1460, true),
            (5, false),
            (193, false),
        ] {
            let error = anyhow::Error::from(windows::core::Error::from_hresult(
                windows::core::HRESULT::from_win32(code),
            ))
            .context("Store activation failed");
            assert_eq!(should_retry_startup(&error, 1), retryable);
            assert!(!should_retry_startup(&error, 2));
        }
        let error = windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_APPLICATION_ACTIVATION_TIMED_OUT,
        )
        .into();
        assert!(should_retry_startup(&error, 1));
        assert!(!should_retry_startup(&error, 2));
    }

    #[test]
    fn startup_exit_message_preserves_native_exit_code() {
        let error = crate::codex_startup_patch::StartupProcessExited {
            process_id: Some(42),
            exit_code: Some(0xC0000005),
        };
        assert!(error.to_string().contains("PID 42"));
        assert!(error.to_string().contains("0xC0000005"));
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn test_handshake(
        listener: tokio::net::TcpListener,
        token: &[u8],
    ) -> (CliWrapperHandshake, PathBuf) {
        let marker_path = std::env::temp_dir().join(format!(
            "codey-cli-wrapper-test-{}.json",
            crate::uuid::Uuid::new_v4().simple()
        ));
        (
            CliWrapperHandshake {
                listener,
                token: token.to_vec(),
                marker_path: marker_path.clone(),
            },
            marker_path,
        )
    }

    #[tokio::test(start_paused = true)]
    async fn startup_retry_requires_a_transient_error_and_is_limited_to_two_attempts() {
        let updated = || anyhow::Error::new(WindowsPackageChanged);
        assert!(should_retry_startup(&updated(), 1));
        assert!(!should_retry_startup(&updated(), 2));
        let cleaned = startup_activation_error_after_cleanup(updated(), Ok(()), Ok(()));
        assert!(should_retry_startup(&cleaned, 1));
        assert!(!should_retry_startup(&cleaned, 2));
        assert!(cleaned.is::<recovery::IntegrationFailure>());
        for (stopped, cleared) in [
            (Err(anyhow::anyhow!("process still running")), Ok(())),
            (Ok(()), Err(anyhow::anyhow!("cleanup failed"))),
        ] {
            assert!(!should_retry_startup(
                &startup_activation_error_after_cleanup(updated(), stopped, cleared),
                1,
            ));
        }
        let timeout = || {
            anyhow::Error::from(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "not ready",
            ))
        };
        let transient = crate::codex_startup_patch::CliWrapperFailure {
            message: "运行文件暂时被占用".to_string(),
            retryable: true,
        }
        .into();
        let invalid = crate::codex_startup_patch::CliWrapperFailure {
            message: "运行时配置无效".to_string(),
            retryable: false,
        }
        .into();
        let exited: anyhow::Error = crate::codex_startup_patch::StartupProcessExited {
            process_id: Some(7),
            exit_code: Some(1),
        }
        .into();
        for (code, retryable) in [
            (5, false),
            (193, false),
            (32, cfg!(windows)),
            (33, cfg!(windows)),
        ] {
            let error = std::io::Error::from_raw_os_error(code).into();
            assert_eq!(startup_error_allows_retry(&error), retryable);
        }
        assert!(should_retry_startup(&timeout(), 1));
        assert!(should_retry_startup(&transient, 1));
        assert!(should_retry_startup(&exited, 1));
        assert!(!should_retry_startup(&invalid, 1));
        assert!(!should_retry_startup(&timeout(), 2));
        tokio::time::advance(Duration::from_secs(60)).await;
        assert!(should_retry_startup(&timeout(), 1));
        assert!(!should_retry_startup(&timeout(), 2));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn cli_wrapper_wait_respects_the_callers_deadline() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let (handshake, _) = test_handshake(listener, b"token");
        let deadline = tokio::time::Instant::now() + Duration::from_millis(80);
        let result = tokio::time::timeout(
            Duration::from_millis(500),
            confirm_cli_wrapper_startup(handshake, deadline, None),
        )
        .await
        .expect("the wrapper wait may not reset the caller's deadline");
        assert!(startup_error_allows_retry(&result.unwrap_err()));
        assert!(tokio::time::Instant::now() >= deadline);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn cli_retry_gets_a_full_readiness_window() {
        use tokio::io::AsyncWriteExt;

        let first_listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let (first_handshake, _) = test_handshake(first_listener, b"token");
        let error = confirm_cli_wrapper_startup(
            first_handshake,
            tokio::time::Instant::now() + Duration::from_millis(40),
            None,
        )
        .await
        .unwrap_err();
        assert!(should_retry_startup(&error, 1));

        // Simulate slow process cleanup, then start the new readiness window.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(60)).await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (handshake, _) = test_handshake(listener, b"token");
        let sender = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(45)).await;
            tokio::time::resume();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream.write_all(b"token").await.unwrap();
        });
        confirm_cli_wrapper_startup(
            handshake,
            tokio::time::Instant::now() + crate::codex_startup_patch::STARTUP_CLI_READY_TIMEOUT,
            None,
        )
        .await
        .unwrap();
        sender.await.unwrap();
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn cli_launch_failure_returns_its_cause() {
        use tokio::io::AsyncWriteExt;
        for retryable in [false, true] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let (handshake, _) = test_handshake(listener, b"token");
            let sender = tokio::spawn(async move {
                let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
                stream.write_all(b"token!").await.unwrap();
                stream
                    .write_all(
                        serde_json::to_string(&crate::codex_startup_patch::CliWrapperFailure {
                            message: "CreateProcess failed: os error 193".to_string(),
                            retryable,
                        })
                        .unwrap()
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            });
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                confirm_cli_wrapper_startup(
                    handshake,
                    tokio::time::Instant::now()
                        + crate::codex_startup_patch::STARTUP_CLI_READY_TIMEOUT,
                    None,
                ),
            )
            .await
            .expect("an explicit CLI launch failure must return immediately");
            let error = result.unwrap_err();
            assert!(format!("{error:#}").contains("os error 193"));
            assert_eq!(startup_error_allows_retry(&error), retryable);
            sender.await.unwrap();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn cli_handshake_requires_authenticated_exec_completion() {
        use tokio::io::AsyncWriteExt;

        for failed in [false, true] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            let (handshake, _) = test_handshake(listener, b"token");
            let sender = tokio::spawn(async move {
                let mut invalid = tokio::net::TcpStream::connect(address).await.unwrap();
                invalid.write_all(b"invalid").await.unwrap();
                drop(invalid);
                let mut valid = tokio::net::TcpStream::connect(address).await.unwrap();
                valid.write_all(b"token").await.unwrap();
                if failed {
                    valid.write_all(b"!").await.unwrap();
                } else {
                    // 创建进程超过读超时窗口，仍应等到明确的执行结果。
                    tokio::time::sleep(Duration::from_millis(70)).await;
                }
            });
            let result = wait_for_cli_wrapper_with_timings(
                handshake,
                tokio::time::Instant::now() + crate::codex_startup_patch::STARTUP_CLI_READY_TIMEOUT,
                Duration::from_millis(40),
                Duration::from_millis(10),
            )
            .await;
            assert_eq!(result.is_err(), failed);
            sender.await.unwrap();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn cli_wrapper_marker_confirms_execution_or_failure_without_a_connection() {
        use crate::codex_startup_patch::{
            CliWrapperFailure, CliWrapperMarker, CliWrapperMarkerStatus,
        };

        for failed in [false, true] {
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let (handshake, marker_path) = test_handshake(listener, b"token");
            let writer_path = marker_path.clone();
            let writer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                CliWrapperMarker::new(CliWrapperMarkerStatus::Launching)
                    .write(&writer_path)
                    .unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
                let mut marker = CliWrapperMarker::new(if failed {
                    CliWrapperMarkerStatus::Failed
                } else {
                    CliWrapperMarkerStatus::Executed
                });
                if failed {
                    marker.message = Some("运行文件暂时被占用".to_string());
                    marker.retryable = Some(true);
                }
                marker.write(&writer_path).unwrap();
            });
            let result = wait_for_cli_wrapper_with_timings(
                handshake,
                tokio::time::Instant::now() + Duration::from_secs(5),
                Duration::from_millis(750),
                Duration::from_millis(10),
            )
            .await;
            writer.await.unwrap();
            if failed {
                let error = result.unwrap_err();
                let failure = error
                    .downcast_ref::<CliWrapperFailure>()
                    .expect("a failed marker must surface as a wrapper failure");
                assert!(failure.message.contains("被占用"));
                assert!(failure.retryable);
            } else {
                result.unwrap();
            }
            assert!(!marker_path.exists(), "the launcher removes its marker");
        }
    }

    /// Store packages are activated over COM instead of started as a child
    /// process, which changes how the launch environment is delivered.
    #[test]
    fn windows_packaged_app_dirs_are_detected() {
        assert!(windows_app_dir_supports_packaged_activation(
            std::path::Path::new(
                r"C:\Program Files\WindowsApps\OpenAI.Codex_26.915.4065.0_x64__2p2nqsd0c76g0\app"
            )
        ));
        assert!(!windows_app_dir_supports_packaged_activation(
            std::path::Path::new(r"C:\Users\tester\AppData\Local\Programs\Codex")
        ));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test]
    async fn startup_wait_ends_as_soon_as_the_codex_process_exits() {
        #[cfg(target_os = "macos")]
        let mut command = tokio::process::Command::new("sh");
        #[cfg(target_os = "macos")]
        command.args(["-c", "exit 17"]);
        #[cfg(windows)]
        let mut command = tokio::process::Command::new("cmd");
        #[cfg(windows)]
        command.args(["/d", "/c", "exit /b 17"]);
        let mut child = command.spawn().unwrap();
        let process_id = child.id();
        child.wait().await.unwrap();
        let mut spawned = SpawnedCodex {
            child: Some(child),
            process_id,
            #[cfg(windows)]
            startup_process: None,
            #[cfg(unix)]
            unix_processes: UnixCodexProcesses::for_child(process_id),
            performance_status: String::new(),
            performance_detail: String::new(),
            startup_injection_mode: String::new(),
        };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let (handshake, marker_path) = test_handshake(listener, b"token");
        let started = std::time::Instant::now();
        let error = confirm_cli_wrapper_startup(
            handshake,
            tokio::time::Instant::now() + crate::codex_startup_patch::STARTUP_CLI_READY_TIMEOUT,
            Some(&mut spawned),
        )
        .await
        .unwrap_err();
        assert!(
            error.is::<crate::codex_startup_patch::StartupProcessExited>(),
            "{error:#}"
        );
        assert!(startup_error_allows_retry(&error));
        assert_eq!(
            error
                .downcast_ref::<crate::codex_startup_patch::StartupProcessExited>()
                .unwrap()
                .exit_code,
            Some(17),
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = std::fs::remove_file(marker_path);
    }

    #[test]
    fn stale_cli_wrapper_markers_are_pruned() {
        let temp = tempfile::tempdir().unwrap();
        let now = std::time::SystemTime::now();
        let old = now - Duration::from_secs(2 * 60 * 60);
        let stale = temp.path().join("stale.json");
        let fresh = temp.path().join("fresh.json");
        let other = temp.path().join("stale.txt");
        for path in [&stale, &fresh, &other] {
            std::fs::write(path, "{}").unwrap();
        }
        for path in [&stale, &other] {
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
        assert_eq!(
            prune_cli_wrapper_markers(temp.path(), now, CLI_WRAPPER_MARKER_MAX_AGE),
            1
        );
        assert!(!stale.exists());
        assert!(fresh.exists());
        assert!(other.exists());
        assert_eq!(
            prune_cli_wrapper_markers(
                &temp.path().join("missing"),
                now,
                CLI_WRAPPER_MARKER_MAX_AGE
            ),
            0
        );
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[tokio::test(start_paused = true)]
    async fn cli_wrapper_accepts_cold_start_within_readiness_deadline() {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let (handshake, _) = test_handshake(listener, b"token");
        let sender = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(18)).await;
            tokio::time::resume();
            let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
            stream.write_all(b"token").await.unwrap();
        });
        confirm_cli_wrapper_startup(
            handshake,
            tokio::time::Instant::now() + crate::codex_startup_patch::STARTUP_CLI_READY_TIMEOUT,
            None,
        )
        .await
        .unwrap();
        sender.await.unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cli_wrapper_restores_environment_after_codex_filters_it() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let codey = temp.path().join("fake codey's executable");
        std::fs::write(
            &codey,
            "#!/bin/sh\nprintf '%s\\n' \"$CODEY_CODEX_CLI_WRAPPER_TARGET\" \"$1\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&codey, std::fs::Permissions::from_mode(0o700)).unwrap();
        let expected = "target with ' quote";
        let wrapper = temp.path().join("codex-cli-wrapper");
        write_macos_cli_wrapper(
            &wrapper,
            &codey,
            &[(
                crate::codex_startup_patch::CLI_WRAPPER_TARGET_ENV.to_string(),
                expected.to_string(),
            )],
        )
        .unwrap();

        let output = std::process::Command::new(&wrapper)
            .env_clear()
            .arg("app-server")
            .output()
            .unwrap();

        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("{expected}\napp-server\n")
        );
        assert_eq!(
            std::fs::metadata(wrapper).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn windows_local_app_data_recovers_filtered_environment() {
        let system_directory = crate::directories::BaseDirs::new().unwrap();
        for value in [None, Some("".into()), Some("relative-directory".into())] {
            assert_eq!(
                windows_local_app_data(value).unwrap(),
                system_directory.data_local_dir()
            );
        }
        let custom_directory = tempfile::tempdir().unwrap();
        assert_eq!(
            windows_local_app_data(Some(custom_directory.path().as_os_str().to_owned())).unwrap(),
            custom_directory.path()
        );
    }

    #[test]
    fn code_mode_host_is_checked_before_launch() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("codex");
        let host = target.with_file_name(if cfg!(windows) {
            "codex-code-mode-host.exe"
        } else {
            "codex-code-mode-host"
        });
        let error = validate_code_mode_host(&target).unwrap_err();
        assert!(format!("{error:#}").contains(&host.to_string_lossy().to_string()));
        std::fs::create_dir(&host).unwrap();
        assert!(validate_code_mode_host(&target).is_err());
        std::fs::remove_dir(&host).unwrap();
        std::fs::write(&host, "test host").unwrap();
        validate_code_mode_host(&target).unwrap();
    }

    #[test]
    fn windows_cli_runtime_survives_codex_cache_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let resources = temp.path().join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        for name in WINDOWS_CLI_RUNTIME_FILES {
            std::fs::write(resources.join(name), format!("payload:{name}")).unwrap();
        }
        let local_app_data = temp.path().join("local-app-data");
        let official_root = local_app_data.join("OpenAI/Codex/bin");
        let current_hash = "0000000000000000";
        let old_hash = "1111111111111111";
        for hash in [current_hash, old_hash] {
            let directory = official_root.join(hash);
            std::fs::create_dir_all(&directory).unwrap();
            std::fs::write(directory.join("codex.exe"), "official runtime").unwrap();
        }
        let target = resources.join("codex.exe");
        let staged = stage_windows_cli_runtime(&target, &local_app_data).unwrap();
        let staged_dir = staged.parent().unwrap();
        std::fs::write(staged_dir.join("reused.marker"), "1").unwrap();

        // 模拟 Codex Desktop 清理自身 bin 下的旧哈希目录。
        for entry in std::fs::read_dir(&official_root).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            let name = name.to_str().unwrap();
            if entry.file_type().unwrap().is_dir()
                && (name.starts_with(&format!(".staging-{current_hash}-"))
                    || (name != current_hash
                        && name.len() == 16
                        && name
                            .bytes()
                            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                        && entry.path().join("codex.exe").exists()))
            {
                std::fs::remove_dir_all(entry.path()).unwrap();
            }
        }
        assert!(!official_root.join(old_hash).exists());
        assert!(official_root.join(current_hash).join("codex.exe").is_file());
        for name in WINDOWS_CLI_RUNTIME_FILES {
            assert_eq!(
                std::fs::read(staged_dir.join(name)).unwrap(),
                format!("payload:{name}").as_bytes()
            );
        }
        assert!(staged_runtime_ready(
            staged_dir,
            &windows_cli_runtime_sources(&target).unwrap()
        ));
        assert_eq!(
            stage_windows_cli_runtime(&target, &local_app_data).unwrap(),
            staged
        );
        assert!(staged_dir.join("reused.marker").exists());
    }

    #[test]
    fn windows_cli_runtime_is_staged_once_and_repaired_when_a_copy_is_damaged() {
        let temp = tempfile::tempdir().unwrap();
        let resources = temp.path().join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        for name in WINDOWS_CLI_RUNTIME_FILES {
            std::fs::write(resources.join(name), format!("payload:{name}")).unwrap();
        }

        let target = resources.join("codex.exe");
        assert_eq!(windows_cli_wrapper_target(temp.path()).unwrap(), target);
        let local_app_data = temp.path().join("local-app-data");
        let staged = stage_windows_cli_runtime(&target, &local_app_data).unwrap();
        let staged_dir = staged.parent().unwrap().to_path_buf();
        assert!(staged.starts_with(local_app_data.join("Codey/codex-runtime")));
        let directory_name = staged_dir.file_name().unwrap().to_str().unwrap();
        assert_eq!(directory_name.len(), 16);
        assert!(directory_name.chars().all(|c| c.is_ascii_hexdigit()));
        for name in WINDOWS_CLI_RUNTIME_FILES {
            assert_eq!(
                std::fs::read(staged_dir.join(name)).unwrap(),
                format!("payload:{name}").as_bytes()
            );
        }
        let manifest: StagedRuntimeManifest = serde_json::from_slice(
            &std::fs::read(staged_dir.join(STAGED_RUNTIME_MANIFEST)).unwrap(),
        )
        .unwrap();
        assert_eq!(manifest.version, STAGED_RUNTIME_MANIFEST_VERSION);
        assert_eq!(manifest.files.len(), WINDOWS_CLI_RUNTIME_FILES.len());
        assert!(manifest.files.iter().all(|file| file.sha256.len() == 64));

        // Unchanged package files reuse the directory without rewriting it.
        std::fs::write(staged_dir.join("reused.marker"), "1").unwrap();
        assert_eq!(
            stage_windows_cli_runtime(&target, &local_app_data).unwrap(),
            staged
        );
        assert!(staged_dir.join("reused.marker").exists());

        // A damaged copy is detected by its size and staged again.
        std::fs::write(&staged, "truncated").unwrap();
        assert_eq!(
            stage_windows_cli_runtime(&target, &local_app_data).unwrap(),
            staged
        );
        assert_eq!(std::fs::read(&staged).unwrap(), b"payload:codex.exe");
        assert!(!staged_dir.join("reused.marker").exists());

        // Missing helper executables must also invalidate the cached directory.
        for name in &WINDOWS_CLI_RUNTIME_FILES[1..] {
            std::fs::remove_file(staged_dir.join(name)).unwrap();
            assert_eq!(
                stage_windows_cli_runtime(&target, &local_app_data).unwrap(),
                staged
            );
            assert_eq!(
                std::fs::read(staged_dir.join(name)).unwrap(),
                format!("payload:{name}").as_bytes()
            );
        }

        // A new package build gets its own directory.
        std::fs::write(&target, "payload:codex.exe v2").unwrap();
        let updated = stage_windows_cli_runtime(&target, &local_app_data).unwrap();
        assert_ne!(updated.parent(), staged.parent());
        assert_eq!(std::fs::read(&updated).unwrap(), b"payload:codex.exe v2");

        // A third build triggers retention and leaves only the current and one recent copy.
        std::fs::write(&target, "payload:codex.exe v3").unwrap();
        let newest = stage_windows_cli_runtime(&target, &local_app_data).unwrap();
        assert_eq!(std::fs::read(&newest).unwrap(), b"payload:codex.exe v3");
        let runtime_root = local_app_data.join("Codey/codex-runtime");
        let complete_copies = std::fs::read_dir(runtime_root)
            .unwrap()
            .flatten()
            .filter(|entry| staged_runtime_complete(&entry.path()))
            .count();
        assert_eq!(complete_copies, 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn windows_cli_runtime_falls_back_when_the_publish_directory_is_locked() {
        let temp = tempfile::tempdir().unwrap();
        let resources = temp.path().join("resources");
        std::fs::create_dir_all(&resources).unwrap();
        for name in WINDOWS_CLI_RUNTIME_FILES {
            std::fs::write(resources.join(name), format!("payload:{name}")).unwrap();
        }
        let local_app_data = temp.path().join("local-app-data");
        let target = resources.join("codex.exe");
        let staged = stage_windows_cli_runtime(&target, &local_app_data).unwrap();
        let staged_dir = staged.parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(&staged_dir).unwrap();
        std::fs::create_dir(&staged_dir).unwrap();
        let locked = staged_dir.join("locked.txt");
        std::fs::write(&locked, "locked").unwrap();
        let status = std::process::Command::new("chflags")
            .arg("uchg")
            .arg(&locked)
            .status()
            .unwrap();
        assert!(status.success(), "chflags uchg failed");

        struct ClearImmutable(std::path::PathBuf);
        impl Drop for ClearImmutable {
            fn drop(&mut self) {
                let _ = std::process::Command::new("chflags")
                    .arg("nouchg")
                    .arg(&self.0)
                    .status();
            }
        }
        let _clear = ClearImmutable(locked);

        let fallback = stage_windows_cli_runtime(&target, &local_app_data).unwrap();
        assert_ne!(fallback.parent(), Some(staged_dir.as_path()));
        let fallback_name = fallback
            .parent()
            .and_then(|path| path.file_name())
            .and_then(|name| name.to_str())
            .unwrap();
        let canonical_name = staged_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap();
        assert!(
            fallback_name.starts_with(&format!("{canonical_name}-")),
            "{fallback_name}"
        );
        for name in WINDOWS_CLI_RUNTIME_FILES {
            assert_eq!(
                std::fs::read(fallback.parent().unwrap().join(name)).unwrap(),
                format!("payload:{name}").as_bytes()
            );
        }
        assert!(staged_dir.join("locked.txt").is_file());
        assert_eq!(
            stage_windows_cli_runtime(&target, &local_app_data).unwrap(),
            fallback
        );
    }
}
