use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

#[cfg(any(windows, test))]
use anyhow::Context;
use anyhow::Result;
#[cfg(windows)]
use tokio::process::Command;

#[cfg(windows)]
use super::build_codex_command;
#[cfg(any(windows, test))]
use super::recovery;
#[cfg(any(windows, test))]
use super::{SpawnedCodex, reap_child_after_cleanup};
#[cfg(windows)]
use crate::error_log;

#[cfg(windows)]
const WINDOWS_CODEX_STOP_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(windows)]
// Codex can spend five seconds draining its native will-quit handlers.
const WINDOWS_CODEX_GRACEFUL_STOP_TIMEOUT: Duration = Duration::from_secs(8);
#[cfg(windows)]
const WINDOWS_STARTUP_PATCH_FAILURE_STOP_TIMEOUT: Duration = Duration::from_secs(20);

#[cfg(windows)]
pub(super) struct WindowsStartupProcess(
    pub(super) std::os::windows::io::OwnedHandle,
    WindowsDesktopProcessIdentity,
    std::sync::Arc<std::sync::atomic::AtomicU32>,
);

#[cfg(any(windows, test))]
#[derive(Clone)]
struct WindowsDesktopProcessIdentity {
    process_id: u32,
    executable_path: std::path::PathBuf,
    creation_time: u64,
    session_id: Option<u32>,
}

#[cfg(windows)]
impl WindowsStartupProcess {
    pub(super) fn package_full_name(&self) -> Result<String> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::Packaging::Appx::{
            GetPackageFullName, PACKAGE_FULL_NAME_MAX_LENGTH,
        };
        use windows::core::PWSTR;

        let mut name = vec![0u16; PACKAGE_FULL_NAME_MAX_LENGTH as usize + 1];
        let mut length = name.len() as u32;
        unsafe {
            GetPackageFullName(
                HANDLE(self.0.as_raw_handle()),
                &mut length,
                PWSTR(name.as_mut_ptr()),
            )
        }
        .ok()
        .context("读取实际启动的 Windows Store Codex 包标识失败")?;
        String::from_utf16(&name[..length as usize - 1]).map_err(Into::into)
    }

    pub(super) fn open(process_id: u32) -> Result<Self> {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use std::sync::{Arc, atomic::AtomicU32};
        use windows::Win32::Foundation::{FILETIME, HANDLE};
        use windows::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            QueryFullProcessImageNameW,
        };
        use windows::core::PWSTR;

        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                process_id,
            )
        }
        .context("打开 Windows Codex 启动进程句柄失败")?;
        // Keep the process object alive through startup so PID reuse cannot
        // change the process being observed and its exit code remains readable.
        let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle.0) };
        let raw = HANDLE(handle.as_raw_handle());
        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                raw,
                Default::default(),
                PWSTR(path.as_mut_ptr()),
                &mut length,
            )
        }
        .context("读取 Windows Codex 启动进程路径失败")?;
        let executable_path =
            std::path::PathBuf::from(OsString::from_wide(&path[..length as usize]));
        let mut created = FILETIME::default();
        let mut exited = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut kernel, &mut user) }
            .context("读取 Windows Codex 启动进程创建时间失败")?;
        let identity = WindowsDesktopProcessIdentity {
            process_id,
            executable_path,
            creation_time: (u64::from(created.dwHighDateTime) << 32)
                | u64::from(created.dwLowDateTime),
            session_id: codey_runtime_core::windows_process_session_id(process_id),
        };
        Ok(Self(handle, identity, Arc::new(AtomicU32::new(process_id))))
    }

    pub(super) fn process_id(&self) -> u32 {
        self.1.process_id
    }

    pub(super) fn tracked_process_id(&self) -> std::sync::Arc<std::sync::atomic::AtomicU32> {
        std::sync::Arc::clone(&self.2)
    }

    /// 启动入口可在创建桌面子进程后正常退出，后续继续观察该子进程。
    pub(super) fn refresh(&mut self) -> Result<bool> {
        let mut visited = HashSet::from([(self.1.process_id, self.1.creation_time)]);
        loop {
            match self.exit_code()? {
                None => return Ok(true),
                Some(0) => {}
                Some(_) => return Ok(false),
            }
            let processes = codey_runtime_core::windows_enumerate_processes()
                .context("查找 Windows Codex 启动入口的桌面子进程失败")?;
            let candidates = windows_desktop_successors(
                &self.1,
                processes.iter().map(|process| {
                    (
                        process.process_id,
                        process.parent_process_id,
                        process.executable_path.as_deref(),
                        process.creation_time,
                        process.session_id,
                    )
                }),
            );
            let mut desktop = None;
            let mut last_live_error = None;
            for (process_id, creation_time) in candidates {
                if !visited.insert((process_id, creation_time)) {
                    continue;
                }
                let mut successor = match Self::open(process_id) {
                    Ok(successor) if successor.1.creation_time == creation_time => successor,
                    Ok(successor) => {
                        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                            "launcher.windows_desktop_candidate_skipped",
                            serde_json::json!({
                                "launcherProcessId": self.process_id(),
                                "candidateProcessId": process_id,
                                "reason": "creation_time_changed",
                                "expectedCreationTime": creation_time,
                                "actualCreationTime": successor.1.creation_time,
                            }),
                        );
                        continue;
                    }
                    Err(error) => {
                        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                            "launcher.windows_desktop_candidate_skipped",
                            serde_json::json!({
                                "launcherProcessId": self.process_id(),
                                "candidateProcessId": process_id,
                                "reason": "open_failed",
                                "detail": format!("{error:#}"),
                            }),
                        );
                        continue;
                    }
                };
                match successor.is_desktop_main_process() {
                    Ok(true) => {
                        successor.2 = std::sync::Arc::clone(&self.2);
                        desktop = Some(successor);
                        break;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        let candidate_alive = successor.exit_code().ok().flatten().is_none();
                        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                            "launcher.windows_desktop_candidate_skipped",
                            serde_json::json!({
                                "launcherProcessId": self.process_id(),
                                "candidateProcessId": process_id,
                                "candidateAlive": candidate_alive,
                                "reason": "command_line_query_failed",
                                "detail": format!("{error:#}"),
                            }),
                        );
                        if candidate_alive {
                            last_live_error = Some(error);
                        }
                    }
                }
            }
            let Some(successor) = desktop else {
                if let Some(error) = last_live_error {
                    return Err(error);
                }
                return Ok(false);
            };
            let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                "launcher.windows_desktop_process_handoff",
                serde_json::json!({
                    "launcherProcessId": self.process_id(),
                    "processId": successor.process_id(),
                    "executablePath": successor.1.executable_path,
                }),
            );
            // Update the shared PID while both kernel handles are open so the
            // published PID never refers to a released process object.
            self.2
                .store(successor.process_id(), std::sync::atomic::Ordering::Release);
            *self = successor;
        }
    }

    fn is_desktop_main_process(&self) -> Result<bool> {
        use std::os::windows::io::AsRawHandle;
        use windows::Wdk::System::Threading::{
            NtQueryInformationProcess, ProcessCommandLineInformation,
        };
        use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree, UNICODE_STRING};
        use windows::Win32::UI::Shell::CommandLineToArgvW;
        use windows::core::PCWSTR;

        let handle = HANDLE(self.0.as_raw_handle());
        let mut length = 0;
        let status = unsafe {
            NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                std::ptr::null_mut(),
                0,
                &mut length,
            )
        };
        if length == 0 {
            status
                .ok()
                .context("读取 Windows Codex 子进程命令行长度失败")?;
            anyhow::bail!(
                "Windows Codex 子进程命令行长度为空：PID {}",
                self.process_id()
            );
        }
        let mut buffer = vec![0usize; (length as usize).div_ceil(std::mem::size_of::<usize>())];
        unsafe {
            NtQueryInformationProcess(
                handle,
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        }
        .ok()
        .context("读取 Windows Codex 子进程命令行失败")?;
        let command_line = unsafe { &*buffer.as_ptr().cast::<UNICODE_STRING>() };
        let utf16_len = usize::from(command_line.Length) / std::mem::size_of::<u16>();
        anyhow::ensure!(
            !command_line.Buffer.is_null() && utf16_len > 0,
            "Windows Codex 子进程命令行为空：PID {}",
            self.process_id()
        );
        // UNICODE_STRING is length-delimited and not guaranteed to be NUL-terminated.
        let mut command_line_utf16 = Vec::with_capacity(utf16_len + 1);
        command_line_utf16.extend_from_slice(unsafe {
            std::slice::from_raw_parts(command_line.Buffer.0, utf16_len)
        });
        command_line_utf16.push(0);
        let mut count = 0;
        let arguments =
            unsafe { CommandLineToArgvW(PCWSTR(command_line_utf16.as_ptr()), &mut count) };
        anyhow::ensure!(
            !arguments.is_null(),
            "解析 Windows Codex 子进程命令行失败：PID {}",
            self.process_id()
        );
        let arguments_slice = unsafe { std::slice::from_raw_parts(arguments, count as usize) };
        let decoded = arguments_slice
            .iter()
            .skip(1)
            .map(|argument| {
                unsafe { argument.to_string() }.context("解码 Windows Codex 子进程参数失败")
            })
            .collect::<Result<Vec<_>>>();
        let _ = unsafe { LocalFree(HLOCAL(arguments.cast())) };
        Ok(is_desktop_main_arguments(&decoded?))
    }

    pub(super) fn exit_code(&self) -> Result<Option<u32>> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

        let handle = HANDLE(self.0.as_raw_handle());
        match unsafe { WaitForSingleObject(handle, 0) } {
            WAIT_TIMEOUT => Ok(None),
            WAIT_OBJECT_0 => {
                let mut code = 0;
                unsafe { GetExitCodeProcess(handle, &mut code) }
                    .context("读取 Windows Codex 退出码失败")?;
                Ok(Some(code))
            }
            _ => Err(windows::core::Error::from_win32())
                .context("检测 Windows Codex 启动进程状态失败"),
        }
    }
}

#[cfg(any(windows, test))]
fn is_desktop_main_arguments<I, S>(arguments: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    !arguments.into_iter().any(|argument| {
        let argument = argument.as_ref();
        argument == "--type" || argument.starts_with("--type=") || argument == "--crashpad-handler"
    })
}

#[cfg(any(windows, test))]
fn windows_desktop_successors<'a>(
    launcher: &WindowsDesktopProcessIdentity,
    processes: impl IntoIterator<Item = (u32, u32, Option<&'a Path>, Option<u64>, Option<u32>)>,
) -> Vec<(u32, u64)> {
    let Some(app_dir) = launcher.executable_path.parent() else {
        return Vec::new();
    };
    let mut candidates = processes
        .into_iter()
        .filter(|(_, parent_process_id, path, created, session_id)| {
            *parent_process_id == launcher.process_id
                && created.is_some_and(|time| time >= launcher.creation_time)
                && launcher.session_id.is_some()
                && *session_id == launcher.session_id
                && path.is_some_and(|path| {
                    let normalized = normalized_windows_path(path);
                    normalized
                        .rsplit_once('\\')
                        .is_some_and(|(_, name)| WINDOWS_CODEX_EXECUTABLE_NAMES.contains(&name))
                        && windows_executable_sits_at_app_root(path, app_dir)
                })
        })
        .map(|(process_id, _, _, created, _)| (process_id, created.unwrap()))
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(process_id, created)| (*created, *process_id));
    candidates
}

#[cfg(windows)]
pub(super) fn windows_startup_process_details(
    app_dir: &Path,
    process_id: Option<u32>,
) -> serde_json::Value {
    match codey_runtime_core::windows_enumerate_processes() {
        Ok(processes) => serde_json::Value::Array(
            processes
                .iter()
                .filter(|process| {
                    Some(process.process_id) == process_id
                        || process
                            .executable_path
                            .as_deref()
                            .is_some_and(|path| windows_path_is_within(path, app_dir))
                })
                .map(|process| {
                    serde_json::json!({
                        "processId": process.process_id,
                        "parentProcessId": process.parent_process_id,
                        "executableName": process.exe_file,
                        "executablePath": process.executable_path,
                        "creationTime": process.creation_time,
                        "sessionId": process.session_id,
                    })
                })
                .collect(),
        ),
        Err(error) => serde_json::json!({ "queryError": format!("{error:#}") }),
    }
}

#[cfg(any(windows, test))]
pub(super) fn windows_package_full_name(app_dir: &Path) -> Option<String> {
    codey_runtime_core::app_paths::packaged_app_full_name(app_dir)
}

#[cfg(any(windows, test))]
#[derive(Debug)]
pub(super) struct WindowsPackageChanged;

#[cfg(any(windows, test))]
impl std::fmt::Display for WindowsPackageChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Windows Store Codex 包已更新，需要重新准备启动环境")
    }
}

#[cfg(any(windows, test))]
impl std::error::Error for WindowsPackageChanged {}

#[cfg(windows)]
pub(super) fn registered_windows_packages(package_full_name: &str) -> Result<Vec<String>> {
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::Storage::Packaging::Appx::{
        FindPackagesByPackageFamily, PACKAGE_FILTER_HEAD,
    };
    use windows::core::{PCWSTR, PWSTR};

    let app_id =
        codey_runtime_core::app_paths::packaged_app_user_model_id(Path::new(package_full_name))
            .context("无法识别 Windows Store Codex 包标识")?;
    let (family, _) = app_id
        .split_once('!')
        .context("Windows Store Codex 包标识无效")?;
    let family = family.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let mut count = 0;
    let mut length = 0;
    let status = unsafe {
        FindPackagesByPackageFamily(
            PCWSTR(family.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &mut count,
            None,
            &mut length,
            PWSTR::null(),
            None,
        )
    };
    if status != ERROR_INSUFFICIENT_BUFFER {
        status.ok().context("查询当前用户的 Codex 注册包失败")?;
        return Ok(Vec::new());
    }
    let mut names = vec![PWSTR::null(); count as usize];
    let mut buffer = vec![0u16; length as usize];
    unsafe {
        FindPackagesByPackageFamily(
            PCWSTR(family.as_ptr()),
            PACKAGE_FILTER_HEAD,
            &mut count,
            Some(names.as_mut_ptr()),
            &mut length,
            PWSTR(buffer.as_mut_ptr()),
            None,
        )
    }
    .ok()
    .context("读取当前用户的 Codex 注册包失败")?;
    names[..count as usize]
        .iter()
        .map(|name| unsafe { name.to_string() }.map_err(Into::into))
        .collect()
}

#[cfg(windows)]
pub(super) fn refresh_windows_packaged_app_dir(app_dir: &Path) -> Result<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows::Win32::Storage::Packaging::Appx::GetPackagePathByFullName;
    use windows::core::{PCWSTR, PWSTR};

    let Some(previous) = windows_package_full_name(app_dir) else {
        return Ok(app_dir.to_path_buf());
    };
    let packages = registered_windows_packages(&previous)?;
    anyhow::ensure!(
        packages.len() == 1,
        "无法唯一确定当前用户的 Windows Store Codex 注册包"
    );
    let current = &packages[0];
    // Keep an explicit executable selection within the same registered package.
    // Re-resolving its package root can lose that selection when layouts coexist.
    if previous == *current && app_dir.try_exists()? {
        return Ok(app_dir.to_path_buf());
    }
    let name = current.encode_utf16().chain(Some(0)).collect::<Vec<_>>();
    let mut length = 0;
    let status =
        unsafe { GetPackagePathByFullName(PCWSTR(name.as_ptr()), &mut length, PWSTR::null()) };
    if status != ERROR_INSUFFICIENT_BUFFER {
        status
            .ok()
            .context("查询 Windows Store Codex 安装路径失败")?;
    }
    anyhow::ensure!(length > 1, "Windows Store Codex 安装路径为空");
    let mut buffer = vec![0u16; length as usize];
    unsafe {
        GetPackagePathByFullName(
            PCWSTR(name.as_ptr()),
            &mut length,
            PWSTR(buffer.as_mut_ptr()),
        )
    }
    .ok()
    .context("读取 Windows Store Codex 安装路径失败")?;
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(
        &buffer[..length as usize - 1],
    ));
    let path = codey_runtime_core::app_paths::normalize_codex_app_path_checked(&path)
        .context("无法确定当前 Windows Store Codex 包的启动程序")?;
    if previous != *current {
        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
            "launcher.windows_package_refreshed",
            serde_json::json!({ "previousPackage": previous, "package": current }),
        );
    }
    Ok(path)
}

#[cfg(any(windows, test))]
pub(super) fn normalized_windows_path(path: &std::path::Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_start_matches(r"\\?\")
        .to_ascii_lowercase()
}

#[cfg(any(windows, test))]
pub(super) fn windows_codex_launch_environment(
    environment: &[(String, String)],
    home: &Path,
) -> Result<Vec<(String, String)>> {
    let home = std::path::absolute(home).context("解析 Codex 配置目录失败")?;
    let home = home.to_str().context("Codex 配置目录不是有效 UTF-8")?;
    let mut environment = environment
        .iter()
        .filter(|(name, _)| {
            !name.eq_ignore_ascii_case("CODEX_HOME")
                && !name.eq_ignore_ascii_case("CODEX_ELECTRON_ENABLE_WINDOWS_COMPUTER_USE")
        })
        .cloned()
        .collect::<Vec<_>>();
    // Store 激活不继承 Codey 进程的环境，显式使用准备配置时的同一目录，并解锁内置 Windows Computer Use。
    environment.push(("CODEX_HOME".to_string(), home.to_string()));
    environment.push((
        "CODEX_ELECTRON_ENABLE_WINDOWS_COMPUTER_USE".to_string(),
        "1".to_string(),
    ));
    Ok(environment)
}

#[cfg(any(windows, test))]
pub(super) fn requires_codex_home_environment(configured_home: Option<&std::ffi::OsStr>) -> bool {
    configured_home.is_some_and(|home| !home.to_string_lossy().trim().is_empty())
}

#[cfg(any(windows, test))]
fn windows_packaged_launch_needs_environment(
    environment: &[(String, String)],
    configured_home: Option<&std::ffi::OsStr>,
) -> bool {
    !environment.is_empty() || requires_codex_home_environment(configured_home)
}

#[cfg(any(windows, test))]
fn windows_can_fallback_to_activation(environment_required: bool, error: &anyhow::Error) -> bool {
    // IntegrationFailure is created only before spawn or after confirmed
    // cleanup. Identity changes require package refresh, never this fallback.
    !environment_required && error.is::<recovery::IntegrationFailure>()
}

#[cfg(windows)]
pub(super) async fn spawn_windows_codex(
    app_dir: &std::path::Path,
    debug_port: u16,
    extra_args: &[String],
    environment: &[(String, String)],
    require_launch_environment: bool,
) -> Result<(SpawnedCodex, bool)> {
    anyhow::ensure!(
        !require_launch_environment || !environment.is_empty(),
        "Codex 启动环境未能应用，已停止启动"
    );
    let needs_packaged_environment = windows_packaged_launch_needs_environment(
        environment,
        std::env::var_os("CODEX_HOME").as_deref(),
    );
    let environment_required = require_launch_environment
        || requires_codex_home_environment(std::env::var_os("CODEX_HOME").as_deref());
    let environment =
        windows_codex_launch_environment(environment, crate::codex_config::codex_home())?;
    if let Some(codey_runtime_core::launcher::CodexLaunch::PackagedActivation {
        app_user_model_id,
        arguments,
        ..
    }) = codey_runtime_core::launcher::build_packaged_activation(app_dir, debug_port, extra_args)
    {
        return activate_windows_codex(
            app_dir,
            &app_user_model_id,
            &arguments,
            needs_packaged_environment.then_some(environment.as_slice()),
            environment_required,
        )
        .await;
    }

    let command = build_codex_command(app_dir, debug_port, extra_args);
    let executable = command
        .first()
        .ok_or_else(|| anyhow::anyhow!("Codex 启动命令为空"))?;
    let mut child_command = Command::new(executable);
    child_command.args(&command[1..]);
    child_command.envs(environment.iter().map(|(name, value)| (name, value)));
    // A stale WSL_DISTRO_NAME inherited by the native Windows app makes
    // current Codex builds synchronously probe wsl.exe during startup.
    child_command.env_remove("WSL_DISTRO_NAME");
    child_command.env_remove("__COMPAT_LAYER");
    child_command.creation_flags(codey_runtime_core::windows_create_no_window());
    let child = child_command
        .spawn()
        .with_context(|| format!("启动 Codex 失败：{executable}"))?;
    let process_id = child.id();
    let startup_process = process_id.and_then(|process_id| {
        WindowsStartupProcess::open(process_id)
            .map_err(|error| {
                error_log::record_failure(
                    "process_watch_failed",
                    "capture_windows_startup_process",
                    format!("{error:#}"),
                    serde_json::json!({ "processId": process_id }),
                );
                error
            })
            .ok()
    });
    Ok((
        SpawnedCodex {
            child: Some(child),
            process_id,
            startup_process,
            performance_status: String::new(),
            performance_detail: String::new(),
            startup_injection_mode: String::new(),
        },
        !environment.is_empty(),
    ))
}

#[cfg(windows)]
pub(super) async fn activate_windows_codex(
    app_dir: &Path,
    app_user_model_id: &str,
    arguments: &str,
    environment: Option<&[(String, String)]>,
    environment_required: bool,
) -> Result<(SpawnedCodex, bool)> {
    use super::windows_activation::ActivationSupervisor;
    use super::windows_packaged::{
        WindowsPackageDebugSession, cancel_resume_feedback, wait_for_resume,
        wait_for_resume_failure,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    };

    let (mut package_debug_session, environment_applied) = if let Some(environment) = environment {
        match WindowsPackageDebugSession::start(app_dir, environment) {
            Ok(session) => (session, true),
            Err(error) if windows_can_fallback_to_activation(environment_required, &error) => {
                let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                    "launcher.windows_package_environment_unavailable",
                    serde_json::json!({"detail": format!("{error:#}"), "fallback": "ordinary_activation"}),
                );
                (WindowsPackageDebugSession::clean()?, false)
            }
            Err(error) => return Err(error),
        }
    } else {
        (WindowsPackageDebugSession::clean()?, false)
    };
    let feedback = package_debug_session.feedback_path();
    package_debug_session.begin_activation();
    let diagnostics_app_dir = app_dir.to_path_buf();
    let app_dir = app_dir.to_path_buf();
    let app_user_model_id = app_user_model_id.to_owned();
    let arguments = arguments.to_owned();
    let cancelled = Arc::new(AtomicBool::new(false));
    let last_process_id = AtomicU32::new(0);
    let (reply, response) = tokio::sync::oneshot::channel();
    // Cleanup ownership survives the caller's timeout or cancellation.
    tokio::spawn(async move {
        let activation = async {
            let existing_process_ids = codey_runtime_core::windows_enumerate_processes()
                .context("检测 Windows Store 激活前的已有进程失败")?
                .into_iter()
                .map(|process| process.process_id)
                .collect::<HashSet<_>>();
            anyhow::ensure!(
                !cancelled.load(Ordering::Acquire),
                "Windows Store 启动已取消"
            );
            let mut process_id =
                codey_runtime_core::launcher::activate_packaged_app(&app_user_model_id, &arguments)
                    .await?;
            last_process_id.store(process_id, Ordering::Release);
            if activation_reused_existing_process(&existing_process_ids, process_id) {
                // Reused processes cannot carry this attempt's ports or environment.
                terminate_windows_codex_processes(&app_dir, Some(process_id))
                    .await
                    .context("停止被 Windows Store 激活复用的旧 Codex 实例失败")?;
                last_process_id.store(0, Ordering::Release);
                let retry_existing_process_ids = codey_runtime_core::windows_enumerate_processes()
                    .context("检测 Windows Store 重新激活前的已有进程失败")?
                    .into_iter()
                    .map(|process| process.process_id)
                    .collect::<HashSet<_>>();
                anyhow::ensure!(
                    !cancelled.load(Ordering::Acquire),
                    "Windows Store 启动已取消"
                );
                process_id = codey_runtime_core::launcher::activate_packaged_app(
                    &app_user_model_id,
                    &arguments,
                )
                .await
                .context("重新激活 Windows Store Codex 失败")?;
                last_process_id.store(process_id, Ordering::Release);
                anyhow::ensure!(
                    !activation_reused_existing_process(&retry_existing_process_ids, process_id),
                    "Windows Store Codex 再次复用了已有进程 {process_id}，本次 CDP 启动参数未能可靠生效"
                );
            }
            let startup_process = WindowsStartupProcess::open(process_id)
                .map_err(|error| {
                    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                        "launcher.process_probe_failed",
                        serde_json::json!({"processId": process_id, "detail": format!("{error:#}")}),
                    );
                    error
                })
                .context("无法确认实际启动的 Windows Store Codex 包")?;
            let actual = startup_process.package_full_name()?;
            let package_check =
                windows_package_full_name(&app_dir).as_deref() == Some(actual.as_str());
            if !package_check {
                let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
                    "launcher.windows_package_changed_during_activation",
                    serde_json::json!({"expectedPackage": windows_package_full_name(&app_dir), "actualPackage": actual, "processId": process_id}),
                );
                return Err(WindowsPackageChanged.into());
            }
            // ActivateApplication can return before Windows runs our debugger.
            // Keep its state file and package settings until the helper has
            // actually resumed this process, within the supervised timeout.
            wait_for_resume(feedback.as_deref(), process_id).await?;
            Ok((
                SpawnedCodex {
                    child: None,
                    process_id: Some(process_id),
                    startup_process: Some(startup_process),
                    performance_status: String::new(),
                    performance_detail: String::new(),
                    startup_injection_mode: String::new(),
                },
                environment_applied,
            ))
        };
        let stop = || async {
            let cancelled_feedback = if cancelled.load(Ordering::Acquire) {
                cancel_resume_feedback(feedback.as_deref())
            } else {
                Ok(())
            };
            let process_id = last_process_id.load(Ordering::Acquire);
            let stopped = terminate_windows_codex_processes_with_timeout(
                &app_dir,
                (process_id != 0).then_some(process_id),
                WINDOWS_STARTUP_PATCH_FAILURE_STOP_TIMEOUT,
            )
            .await;
            cancelled_feedback?;
            stopped
        };
        if let Err(error) = (ActivationSupervisor {
            cancelled: cancelled.clone(),
            timeout: Duration::from_secs(30),
            settle_timeout: Duration::from_secs(5),
        })
        .run(
            activation,
            wait_for_resume_failure(feedback.clone()),
            stop,
            || package_debug_session.finish(),
            reply,
        )
        .await
        {
            error_log::record_failure(
                "cleanup_failed",
                "cleanup_deferred_windows_activation",
                format!("{error:#}"),
                serde_json::json!({"appPath": app_dir}),
            );
        }
    });
    let result = response
        .await
        .context("Windows Store 启动监督任务中断，已保留待清理状态")??;
    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
        "launcher.windows_package_activated",
        serde_json::json!({
            "processId": result.0.process_id,
            "wrapperEnvironmentApplied": result.1,
            "processHandleCaptured": result.0.startup_process.is_some(),
            "processes": windows_startup_process_details(&diagnostics_app_dir, result.0.process_id),
        }),
    );
    Ok(result)
}

#[cfg(any(windows, test))]
pub(super) fn startup_activation_error_after_cleanup(
    error: anyhow::Error,
    stopped: Result<()>,
    cleared: Result<()>,
) -> anyhow::Error {
    match (stopped, cleared) {
        (Ok(()), Ok(())) => recovery::recoverable_after_cleanup(error),
        (stopped, cleared) => anyhow::anyhow!(
            "{error:#}；Windows 启动清理未完成，已停止重试；进程：{}；兼容环境：{}",
            stopped
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_else(|| "已清理".into()),
            cleared
                .err()
                .map(|error| format!("{error:#}"))
                .unwrap_or_else(|| "已清理".into()),
        ),
    }
}

#[cfg(any(windows, test))]
pub(super) fn activation_reused_existing_process(
    existing_process_ids: &HashSet<u32>,
    process_id: u32,
) -> bool {
    existing_process_ids.contains(&process_id)
}

#[cfg(any(windows, test))]
pub(super) fn process_creation_identity_matches(
    expected_creation_time: Option<u64>,
    actual_creation_time: Option<u64>,
) -> bool {
    match (expected_creation_time, actual_creation_time) {
        (Some(expected), Some(actual)) => expected == actual,
        _ => true,
    }
}

#[cfg(windows)]
pub(super) async fn stop_windows_spawned_codex(
    spawned: &mut SpawnedCodex,
    app_dir: &std::path::Path,
) -> Result<()> {
    if let Some(process) = &mut spawned.startup_process {
        let _ = process.refresh();
        spawned.process_id = Some(process.process_id());
    }
    let process_id = spawned.process_id;
    let process_stop = terminate_windows_codex_processes_with_timeout(
        app_dir,
        process_id,
        WINDOWS_STARTUP_PATCH_FAILURE_STOP_TIMEOUT,
    )
    .await;
    if let Err(error) = &process_stop {
        error_log::record_failure(
            "cleanup_failed",
            "cleanup_windows_after_startup_patch_failure",
            format!("{error:#}"),
            serde_json::json!({
                "appPath": app_dir,
                "processId": process_id,
            }),
        );
        eprintln!("Codex 启动失败后的进程清理失败：{error:#}");
    }
    complete_spawned_codex_cleanup(spawned, process_stop).await
}

#[cfg(any(windows, test))]
pub(super) async fn complete_spawned_codex_cleanup(
    spawned: &mut SpawnedCodex,
    process_stop: Result<()>,
) -> Result<()> {
    // 清理失败时保留同一进程身份，交给启动失败后的统一清理继续处理。
    process_stop?;
    spawned.process_id.take();
    #[cfg(windows)]
    spawned.startup_process.take();
    if let Some(child) = spawned.child.take() {
        reap_child_after_cleanup(child, "reap_child_after_startup_patch_failure").await;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn build_fresh_macos_open_command(
    app_dir: &std::path::Path,
    debug_port: u16,
    extra_args: &[String],
) -> Vec<String> {
    let mut command =
        codey_runtime_core::launcher::build_macos_open_command(app_dir, debug_port, extra_args);
    if command.first().map(String::as_str) == Some("open")
        && !command.iter().any(|part| part == "-n" || part == "--new")
    {
        command.insert(1, "-n".to_string());
    }
    command
}

#[cfg(unix)]
pub(super) fn owned_unix_codex_process_ids(
    processes: &[crate::process_tree::UnixProcessInfo],
    app_dir: &Path,
    process_id: Option<u32>,
    process_group_id: Option<u32>,
    launch_marker: Option<&str>,
) -> HashSet<u32> {
    let current_process_id = std::process::id();
    let path_matcher = crate::process_tree::CanonicalPathMatcher::new(app_dir);
    let roots = processes.iter().filter_map(|process| {
        let matches_root = Some(process.process_id) == process_id
            || Some(process.process_group_id) == process_group_id
            || path_matcher.matches_command(&process.command)
            || launch_marker.is_some_and(|marker| {
                crate::process_tree::command_has_argument(&process.command, marker)
            });
        matches_root.then_some(process.process_id)
    });
    crate::process_tree::process_ids_with_descendants(processes, roots, current_process_id)
}

#[cfg(unix)]
fn owned_unix_process_group(
    processes: &[crate::process_tree::UnixProcessInfo],
    app_dir: &Path,
    process_id: Option<u32>,
    process_group_id: Option<u32>,
    launch_marker: Option<&str>,
) -> Option<u32> {
    let process_group_id = process_group_id?;
    let path_matcher = crate::process_tree::CanonicalPathMatcher::new(app_dir);
    processes
        .iter()
        .any(|process| {
            process.process_group_id == process_group_id
                && (Some(process.process_id) == process_id
                    || path_matcher.matches_command(&process.command)
                    || launch_marker.is_some_and(|marker| {
                        crate::process_tree::command_has_argument(&process.command, marker)
                    }))
        })
        .then_some(process_group_id)
}

#[cfg(unix)]
pub(super) async fn terminate_unix_codex_processes(
    app_dir: &Path,
    process_id: Option<u32>,
    process_group_id: Option<u32>,
    launch_marker: Option<&str>,
) -> Result<usize> {
    let mut known_processes = HashMap::new();
    let mut processes = crate::process_tree::unix_process_snapshot().await?;
    let initially_owned = owned_unix_codex_process_ids(
        &processes,
        app_dir,
        process_id,
        process_group_id,
        launch_marker,
    );
    known_processes.extend(crate::process_tree::identities_for_process_ids(
        &processes,
        &initially_owned,
    ));

    let owned_process_group = owned_unix_process_group(
        &processes,
        app_dir,
        process_id,
        process_group_id,
        launch_marker,
    );
    crate::process_tree::signal_process_group(owned_process_group, libc::SIGTERM)?;
    crate::process_tree::signal_processes(
        &known_processes.keys().copied().collect(),
        libc::SIGTERM,
    )?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let poll_delays = [
        Duration::from_millis(100),
        Duration::from_millis(200),
        Duration::from_millis(350),
        Duration::from_millis(550),
        Duration::from_millis(800),
    ];
    let mut poll_index = 0usize;
    let remaining = loop {
        let currently_owned = owned_unix_codex_process_ids(
            &processes,
            app_dir,
            process_id,
            process_group_id,
            launch_marker,
        );
        let newly_discovered = currently_owned
            .into_iter()
            .filter(|process_id| !known_processes.contains_key(process_id))
            .collect::<HashSet<_>>();
        if !newly_discovered.is_empty() {
            crate::process_tree::signal_processes(&newly_discovered, libc::SIGTERM)?;
            known_processes.extend(crate::process_tree::identities_for_process_ids(
                &processes,
                &newly_discovered,
            ));
        }
        let remaining = crate::process_tree::matching_process_ids(&processes, &known_processes);
        if remaining.is_empty() || tokio::time::Instant::now() >= deadline {
            break remaining;
        }
        let remaining_time = deadline.saturating_duration_since(tokio::time::Instant::now());
        let delay = poll_delays
            .get(poll_index)
            .copied()
            .unwrap_or(Duration::from_millis(800))
            .min(remaining_time);
        poll_index = poll_index.saturating_add(1);
        tokio::time::sleep(delay).await;
        processes = crate::process_tree::unix_process_snapshot().await?;
    };

    if !remaining.is_empty() {
        let owned_process_group = process_group_id.filter(|process_group_id| {
            processes.iter().any(|process| {
                process.process_group_id == *process_group_id
                    && remaining.contains(&process.process_id)
            })
        });
        crate::process_tree::signal_process_group(owned_process_group, libc::SIGKILL)?;
        crate::process_tree::signal_processes(&remaining, libc::SIGKILL)?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let final_snapshot = crate::process_tree::unix_process_snapshot().await?;
        let live_process_ids =
            crate::process_tree::matching_process_ids(&final_snapshot, &known_processes);
        let stubborn_processes = remaining
            .intersection(&live_process_ids)
            .copied()
            .collect::<Vec<_>>();
        if !stubborn_processes.is_empty() {
            anyhow::bail!("强制停止 Codex 进程超时：{stubborn_processes:?}");
        }
    }
    Ok(known_processes.len())
}

#[cfg(target_os = "macos")]
pub(super) fn macos_main_executable_is_running(
    processes: &[crate::process_tree::UnixProcessInfo],
    executable: &std::path::Path,
) -> bool {
    let matcher = crate::process_tree::CanonicalPathMatcher::new(executable);
    processes
        .iter()
        .any(|process| matcher.matches_command(&process.command))
}

#[cfg(target_os = "macos")]
pub(super) async fn macos_codex_is_running(app_dir: &std::path::Path) -> Result<bool> {
    // 启动前只检查 App 的主可执行文件，忽略 app-server 和 Chromium helper。
    let executable = codey_runtime_core::app_paths::build_codex_executable(app_dir);
    let processes = crate::process_tree::unix_process_snapshot().await?;
    Ok(macos_main_executable_is_running(&processes, &executable))
}

#[cfg(any(windows, test))]
fn windows_path_is_within(path: &Path, directory: &Path) -> bool {
    let path = normalized_windows_path(path);
    let directory = normalized_windows_path(directory);
    path == directory
        || path
            .strip_prefix(&directory)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// Executable names shared by every Codex desktop build (Store and standalone).
#[cfg(any(windows, test))]
const WINDOWS_CODEX_EXECUTABLE_NAMES: &[&str] = &["codex.exe", "chatgpt.exe"];

/// A Codex desktop process that holds, or would contend for, Electron's
/// single-instance lock.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WindowsCodexInstance {
    pub(super) process_id: u32,
    pub(super) executable_path: std::path::PathBuf,
}

/// Every Codex desktop process in the snapshot, whichever install it came
/// from. Electron's single-instance lock is keyed by the app, not by its
/// path: a Store package left running, a standalone copy started by hand or a
/// build that updated into a new directory while Codey's saved path still
/// names the old one all make the next launch quit with exit code 0.
///
/// A name alone never qualifies. The launcher is `ChatGPT.exe` or `Codex.exe`
/// inside a Codex directory, and that same directory shape also holds the
/// bundled `resources\codex.exe` — a CLI child many unrelated tools ship a
/// copy of, under that same name with that same relative path, so no rule can
/// tell those apart. It cannot hold the single-instance lock and leaves with
/// its desktop parent, so it is never an instance. Processes whose path cannot
/// be read are skipped because they cannot be terminated with an identity
/// check either.
#[cfg(any(windows, test))]
pub(super) fn windows_codex_instances_from_snapshot<'a>(
    app_dir: &Path,
    processes: impl IntoIterator<Item = (u32, Option<&'a Path>)>,
) -> Vec<WindowsCodexInstance> {
    let current_process_id = std::process::id();
    processes
        .into_iter()
        .filter(|(process_id, _)| *process_id != current_process_id)
        .filter_map(|(process_id, executable_path)| {
            let executable_path = executable_path?;
            // Split on the normalized string rather than `Path::file_name` so
            // the rule reads Windows paths the same way under test on any host.
            let normalized = normalized_windows_path(executable_path);
            let (directories, name) = normalized.rsplit_once('\\')?;
            if !WINDOWS_CODEX_EXECUTABLE_NAMES.contains(&name) {
                return None;
            }
            let codex_owned = windows_executable_sits_at_app_root(executable_path, app_dir)
                || windows_executable_is_inside_codex_app(directories);
            codex_owned.then(|| WindowsCodexInstance {
                process_id,
                executable_path: executable_path.to_path_buf(),
            })
        })
        .collect()
}

/// True for a launcher directly inside the resolved Codex app directory. Only
/// the directory itself counts, so a bundled CLI below it is not an instance.
#[cfg(any(windows, test))]
fn windows_executable_sits_at_app_root(executable_path: &Path, app_dir: &Path) -> bool {
    executable_path
        .parent()
        .is_some_and(|parent| normalized_windows_path(parent) == normalized_windows_path(app_dir))
}

/// True when the launcher sits in an install directory named after Codex:
/// `Codex\ChatGPT.exe` (standalone), `OpenAI\Codex\Codex.exe` (packaged
/// standalone) or `OpenAI.Codex_<version>_<arch>__<publisher>\app\ChatGPT.exe`
/// (Store). Only the two nearest directories are inspected, so a user account
/// named `codex` deeper in the path does not match, and a CLI under
/// `...\codex\bin\` is rejected because its parent is `bin`, not the install
/// directory itself.
#[cfg(any(windows, test))]
fn windows_executable_is_inside_codex_app(normalized_directories: &str) -> bool {
    let names_codex = |segment: &str| segment == "codex" || segment.starts_with("openai.codex");
    let mut segments = normalized_directories.rsplit('\\');
    match segments.next() {
        Some(parent) if names_codex(parent) => true,
        Some("app") => segments.next().is_some_and(names_codex),
        _ => false,
    }
}

/// Short list for user-facing errors: `PID 1（path）、PID 2（path） 等 N 个进程`.
#[cfg(any(windows, test))]
pub(super) fn windows_codex_instances_summary(instances: &[WindowsCodexInstance]) -> String {
    const MAX_LISTED: usize = 3;
    let listed = instances
        .iter()
        .take(MAX_LISTED)
        .map(|instance| {
            format!(
                "PID {}（{}）",
                instance.process_id,
                instance.executable_path.display()
            )
        })
        .collect::<Vec<_>>()
        .join("、");
    if instances.len() > MAX_LISTED {
        format!("{listed} 等 {} 个进程", instances.len())
    } else {
        listed
    }
}

#[cfg(any(windows, test))]
fn ensure_selected_windows_instances(
    app_dir: &Path,
    instances: &[WindowsCodexInstance],
) -> Result<()> {
    anyhow::ensure!(
        instances
            .iter()
            .all(|instance| windows_path_is_within(&instance.executable_path, app_dir)),
        "检测到其他安装目录的 Codex 正在运行，请自行退出后重试：{}",
        windows_codex_instances_summary(instances),
    );
    Ok(())
}

/// Stops only the selected installation. Another channel may own the global
/// single-instance lock; report that conflict without terminating its processes.
#[cfg(windows)]
pub(super) async fn stop_running_windows_codex_instances(
    app_dir: &Path,
) -> Result<Vec<WindowsCodexInstance>> {
    let processes = codey_runtime_core::windows_enumerate_processes()
        .context("检测正在运行的 Windows Codex 失败")?;
    let current_session = codey_runtime_core::windows_process_session_id(std::process::id());
    let instances = windows_codex_instances_from_snapshot(
        app_dir,
        processes
            .iter()
            .filter(|process| windows_process_in_session(process.session_id, current_session))
            .map(|process| (process.process_id, process.executable_path.as_deref())),
    );
    if instances.is_empty() {
        cleanup_stale_windows_codex_tray_icons(app_dir);
        return Ok(instances);
    }
    ensure_selected_windows_instances(app_dir, &instances)?;
    let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
        "launcher.windows_codex_instances_stopping",
        serde_json::json!({
            "appPath": app_dir,
            "instances": instances
                .iter()
                .map(|instance| serde_json::json!({
                    "processId": instance.process_id,
                    "executablePath": instance.executable_path,
                }))
                .collect::<Vec<_>>(),
        }),
    );
    let mut directories: Vec<std::path::PathBuf> = Vec::new();
    for instance in &instances {
        let Some(directory) = instance.executable_path.parent() else {
            continue;
        };
        if !directories
            .iter()
            .any(|known| windows_path_is_within(directory, known))
        {
            directories.push(directory.to_path_buf());
        }
    }
    for directory in directories {
        terminate_windows_codex_processes(&directory, None)
            .await
            .with_context(|| format!("停止正在运行的 Codex 失败：{}", directory.display()))?;
    }
    Ok(instances)
}

/// Brings forward a visible Codex window, e.g. one owned by another Codey
/// instance. Only standard install layouts are recognised because the
/// configured app directory has not been loaded at this point.
#[cfg(windows)]
pub(crate) fn activate_visible_windows_codex_window() -> bool {
    let Ok(processes) = codey_runtime_core::windows_enumerate_processes() else {
        return false;
    };
    let current_session = codey_runtime_core::windows_process_session_id(std::process::id());
    windows_codex_instances_from_snapshot(
        Path::new(""),
        processes
            .iter()
            .filter(|process| windows_process_in_session(process.session_id, current_session))
            .map(|process| (process.process_id, process.executable_path.as_deref())),
    )
    .iter()
    .any(|instance| {
        codey_runtime_core::windows_activate_visible_process_window(instance.process_id)
    })
}

/// Codey manages only its own logon session. Services shipped inside the Codex
/// install (such as `codex-windows-sandbox-service.exe`) run in session 0 under
/// another account: they hold no desktop single-instance lock and refuse
/// termination. An unknown session stays in scope so an unreadable process is
/// never assumed stopped.
#[cfg(any(windows, test))]
pub(crate) fn windows_process_in_session(
    process_session: Option<u32>,
    current_session: Option<u32>,
) -> bool {
    match (process_session, current_session) {
        (Some(process_session), Some(current_session)) => process_session == current_session,
        _ => true,
    }
}

/// Machine-level services and the elevated sandbox installer are outside
/// desktop cleanup ownership, even when their session or image path cannot be
/// read: retry snapshots also extend descendants without session filtering.
/// Exact names avoid exempting ordinary app helpers with service-like names.
#[cfg(any(windows, test))]
const WINDOWS_CODEX_SERVICE_EXECUTABLE_NAMES: &[&str] = &[
    "codex-windows-sandbox-service.exe",
    "codex-windows-sandbox-setup.exe",
    "elevation_service.exe",
    "elevated_tracing_service.exe",
];

#[cfg(any(windows, test))]
fn windows_executable_name_is_codex_service(name: &str) -> bool {
    WINDOWS_CODEX_SERVICE_EXECUTABLE_NAMES
        .iter()
        .any(|service| name.eq_ignore_ascii_case(service))
}

#[cfg(any(windows, test))]
fn windows_executable_is_codex_service(path: &Path) -> bool {
    normalized_windows_path(path)
        .rsplit_once('\\')
        .is_some_and(|(_, name)| windows_executable_name_is_codex_service(name))
}

/// 托盘 GUID 在各安装目录间共享；只有当前会话没有潜在持有者时才能删除。
#[cfg(any(windows, test))]
fn windows_codex_tray_cleanup_is_safe<'a>(
    app_dir: &Path,
    current_session: Option<u32>,
    processes: impl IntoIterator<Item = (Option<u32>, &'a str, Option<&'a Path>)>,
) -> bool {
    let Some(current_session) = current_session else {
        return false;
    };
    let is_codex_name = |name: &str| {
        WINDOWS_CODEX_EXECUTABLE_NAMES
            .iter()
            .any(|expected| name.eq_ignore_ascii_case(expected))
    };
    !processes.into_iter().any(|(session, name, path)| {
        if !windows_process_in_session(session, Some(current_session)) {
            return false;
        }
        let normalized_path = path.map(normalized_windows_path);
        let path_name = normalized_path
            .as_deref()
            .and_then(|path| path.rsplit('\\').next());
        // Toolhelp 名称和路径来自不同查询；任一指向 Codex 都应阻止清理。
        if is_codex_name(name) || path_name.is_some_and(is_codex_name) {
            return true;
        }
        if windows_executable_name_is_codex_service(name)
            && path_name.is_none_or(|path_name| path_name.eq_ignore_ascii_case(name))
        {
            return false;
        }
        path.is_some_and(|path| windows_path_is_within(path, app_dir))
    })
}

#[cfg(windows)]
fn cleanup_stale_windows_codex_tray_icons(app_dir: &Path) {
    let current_session = codey_runtime_core::windows_process_session_id(std::process::id());
    if current_session.is_none() {
        return;
    }
    // 必须重新枚举；停止阶段的旧 PID 或快照不能排除其他安装刚启动的新实例。
    let Ok(processes) = codey_runtime_core::windows_enumerate_processes() else {
        return;
    };
    if !windows_codex_tray_cleanup_is_safe(
        app_dir,
        current_session,
        processes.iter().map(|process| {
            (
                process.session_id,
                process.exe_file.as_str(),
                process.executable_path.as_deref(),
            )
        }),
    ) {
        return;
    }
    let removed = codey_runtime_core::windows_remove_codex_tray_icons();
    if removed > 0 {
        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
            "launcher.windows_codex_tray_icons_removed",
            serde_json::json!({ "removed": removed }),
        );
    }
}

#[cfg(any(windows, test))]
pub(super) fn windows_owned_process_ids_from_snapshot<'a>(
    app_dir: &Path,
    process_id: Option<u32>,
    processes: impl IntoIterator<Item = (u32, u32, Option<&'a Path>)>,
) -> HashSet<u32> {
    let processes = processes.into_iter().collect::<Vec<_>>();
    let mut process_ids = processes
        .iter()
        .filter(|(candidate_process_id, _, executable_path)| {
            Some(*candidate_process_id) == process_id
                || executable_path.is_some_and(|path| {
                    windows_path_is_within(path, app_dir)
                        && !windows_executable_is_codex_service(path)
                })
        })
        .map(|(candidate_process_id, _, _)| *candidate_process_id)
        .collect::<HashSet<_>>();
    windows_extend_tracked_descendants_from_snapshot(&mut process_ids, processes);
    process_ids
}

#[cfg(any(windows, test))]
pub(super) fn windows_extend_tracked_descendants_from_snapshot<'a>(
    process_ids: &mut HashSet<u32>,
    processes: impl IntoIterator<Item = (u32, u32, Option<&'a Path>)>,
) {
    let processes = processes.into_iter().collect::<Vec<_>>();
    loop {
        let previous_len = process_ids.len();
        for (candidate_process_id, parent_process_id, executable_path) in &processes {
            if process_ids.contains(parent_process_id)
                && !executable_path.is_some_and(windows_executable_is_codex_service)
            {
                process_ids.insert(*candidate_process_id);
            }
        }
        if process_ids.len() == previous_len {
            break;
        }
    }
}

#[cfg(any(windows, test))]
fn windows_discover_tracked_descendants_from_snapshot<'a>(
    expected_creation_times: &HashMap<u32, Option<u64>>,
    processes: impl IntoIterator<Item = (u32, u32, Option<&'a Path>, Option<u64>)>,
) -> HashSet<u32> {
    let processes = processes.into_iter().collect::<Vec<_>>();
    // 已退出或身份未知的父进程不能证明新的父子关系；已捕获的后代由调用方独立保留。
    let mut verified_creation_times = processes
        .iter()
        .filter_map(|(process_id, _, _, creation_time)| {
            let creation_time = (*creation_time)?;
            (expected_creation_times.get(process_id) == Some(&Some(creation_time)))
                .then_some((*process_id, creation_time))
        })
        .collect::<HashMap<_, _>>();
    let mut process_ids = verified_creation_times
        .keys()
        .copied()
        .collect::<HashSet<_>>();
    loop {
        let previous_len = process_ids.len();
        for (process_id, parent_process_id, executable_path, creation_time) in &processes {
            if process_ids.contains(process_id) || expected_creation_times.contains_key(process_id)
            {
                continue;
            }
            let Some(parent_creation_time) =
                verified_creation_times.get(parent_process_id).copied()
            else {
                continue;
            };
            // Toolhelp 保留旧父 PID；早于当前父进程创建的孤儿不属于它。
            if creation_time.is_some_and(|created| created < parent_creation_time)
                || executable_path.is_some_and(windows_executable_is_codex_service)
            {
                continue;
            }
            process_ids.insert(*process_id);
            // 未知身份只用于阻止误报清理成功，不能作为后代发现或终止重试的依据。
            if let Some(creation_time) = creation_time {
                verified_creation_times.insert(*process_id, *creation_time);
            }
        }
        if process_ids.len() == previous_len {
            break;
        }
    }
    process_ids
}

#[cfg(windows)]
pub(super) async fn terminate_windows_codex_processes(
    app_dir: &Path,
    process_id: Option<u32>,
) -> Result<()> {
    terminate_windows_codex_processes_with_timeout(app_dir, process_id, WINDOWS_CODEX_STOP_TIMEOUT)
        .await
}

#[cfg(windows)]
async fn terminate_windows_codex_processes_with_timeout(
    app_dir: &Path,
    process_id: Option<u32>,
    stop_timeout: Duration,
) -> Result<()> {
    terminate_windows_codex_processes_with_snapshot(
        app_dir,
        process_id,
        stop_timeout,
        codey_runtime_core::windows_enumerate_processes,
        async { false },
        terminate_windows_codex_process_if_matches,
    )
    .await?;
    cleanup_stale_windows_codex_tray_icons(app_dir);
    Ok(())
}

#[cfg(windows)]
pub(super) async fn stop_windows_codex_processes(
    app_dir: &Path,
    process_id: Option<u32>,
    renderer_websocket_url: &str,
) -> Result<()> {
    terminate_windows_codex_processes_with_snapshot(
        app_dir,
        process_id,
        WINDOWS_CODEX_STOP_TIMEOUT,
        codey_runtime_core::windows_enumerate_processes,
        async {
            crate::cdp::request_app_quit(renderer_websocket_url)
                .await
                .is_ok()
        },
        terminate_windows_codex_process_if_matches,
    )
    .await?;
    cleanup_stale_windows_codex_tray_icons(app_dir);
    Ok(())
}

#[cfg(windows)]
fn terminate_windows_codex_process_if_matches(
    process_id: u32,
    executable_path: Option<&Path>,
    creation_time: Option<u64>,
) -> bool {
    match (executable_path, creation_time) {
        (Some(path), Some(creation_time)) => {
            codey_runtime_core::windows_terminate_process_if_matches(
                process_id,
                path,
                creation_time,
            )
        }
        (_, Some(creation_time)) => {
            codey_runtime_core::windows_terminate_process_if_creation_matches(
                process_id,
                creation_time,
            )
        }
        _ => false,
    }
}

#[cfg(windows)]
async fn terminate_windows_codex_processes_with_snapshot(
    app_dir: &Path,
    process_id: Option<u32>,
    stop_timeout: Duration,
    mut snapshot: impl FnMut() -> Result<Vec<codey_runtime_core::WindowsProcessInfo>>,
    request_exit: impl std::future::Future<Output = bool>,
    mut terminate: impl FnMut(u32, Option<&Path>, Option<u64>) -> bool,
) -> Result<()> {
    let current_session = codey_runtime_core::windows_process_session_id(std::process::id());
    // Toolhelp names remain available when a service's image path is unreadable.
    let processes = snapshot()
        .context("检测待停止的 Windows Codex 进程失败")?
        .into_iter()
        .filter(|process| windows_process_in_session(process.session_id, current_session))
        .filter(|process| !windows_executable_name_is_codex_service(&process.exe_file))
        .collect::<Vec<_>>();
    let mut process_ids = windows_owned_process_ids_from_snapshot(
        app_dir,
        process_id,
        processes.iter().map(|process| {
            (
                process.process_id,
                process.parent_process_id,
                process.executable_path.as_deref(),
            )
        }),
    );
    process_ids.remove(&std::process::id());
    let mut ordered_process_ids = process_ids.iter().copied().collect::<Vec<_>>();
    ordered_process_ids.sort_by_key(|candidate| {
        let mut depth = 0_usize;
        let mut current = *candidate;
        while let Some(parent_process_id) = processes
            .iter()
            .find(|process| process.process_id == current)
            .map(|process| process.parent_process_id)
            .filter(|parent_process_id| process_ids.contains(parent_process_id))
        {
            depth = depth.saturating_add(1);
            current = parent_process_id;
        }
        std::cmp::Reverse(depth)
    });
    let mut expected_creation_times = process_ids
        .iter()
        .filter_map(|process_id| {
            processes
                .iter()
                .find(|process| process.process_id == *process_id)
                .map(|process| (*process_id, process.creation_time))
        })
        .collect::<HashMap<_, _>>();
    // Capture descendants before app.quit() can orphan them; normal exit also
    // lets Electron unregister its Windows notification-area icon.
    let graceful_exit_requested = !process_ids.is_empty() && request_exit.await;
    let graceful_deadline = tokio::time::Instant::now()
        + if graceful_exit_requested {
            WINDOWS_CODEX_GRACEFUL_STOP_TIMEOUT
        } else {
            Duration::ZERO
        };
    if !graceful_exit_requested {
        for process_id in &ordered_process_ids {
            if let Some(process) = processes
                .iter()
                .find(|process| process.process_id == *process_id)
            {
                let _terminated_natively = terminate(
                    process.process_id,
                    process.executable_path.as_deref(),
                    process.creation_time,
                );
            }
        }
    }
    let deadline = graceful_deadline + stop_timeout;
    loop {
        let current_processes = snapshot()
            .context("确认 Windows Codex 进程清理结果失败")?
            .into_iter()
            .filter(|process| !windows_executable_name_is_codex_service(&process.exe_file))
            .collect::<Vec<_>>();
        let previous_process_ids = process_ids.clone();
        let discovery_process_ids = windows_discover_tracked_descendants_from_snapshot(
            &expected_creation_times,
            current_processes.iter().map(|process| {
                (
                    process.process_id,
                    process.parent_process_id,
                    process.executable_path.as_deref(),
                    process.creation_time,
                )
            }),
        );
        process_ids.extend(discovery_process_ids);
        for discovered_process_id in process_ids.difference(&previous_process_ids) {
            let Some(process) = current_processes
                .iter()
                .find(|process| process.process_id == *discovered_process_id)
            else {
                continue;
            };
            expected_creation_times.insert(*discovered_process_id, process.creation_time);
            if tokio::time::Instant::now() >= graceful_deadline {
                let _terminated_natively = terminate(
                    process.process_id,
                    process.executable_path.as_deref(),
                    process.creation_time,
                );
            }
        }
        let current = current_processes
            .iter()
            .filter(|process| process_ids.contains(&process.process_id))
            .map(|process| {
                (
                    process.process_id,
                    process.exe_file.clone(),
                    process.creation_time,
                )
            })
            .collect::<Vec<_>>();
        let mut remaining =
            windows_stop_survivors(&expected_creation_times, &current, &process_ids);
        if remaining.is_empty() {
            return Ok(());
        }
        if tokio::time::Instant::now() < graceful_deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        }
        remaining.sort_by_key(|(process_id, _, _)| {
            ordered_process_ids
                .iter()
                .position(|candidate| candidate == process_id)
                .map_or(0, |index| index + 1)
        });
        if tokio::time::Instant::now() < deadline {
            // Windows exits lag behind TerminateProcess (pending I/O,
            // throttled children, antivirus scans) and a first attempt can
            // race with process teardown. Re-issue creation-identity-checked
            // terminations while waiting instead of giving up on survivors.
            for (process_id, _, expected_creation_time) in &remaining {
                if let Some(expected_creation_time) = expected_creation_time {
                    let _terminated_again =
                        terminate(*process_id, None, Some(*expected_creation_time));
                }
            }
        } else {
            anyhow::bail!(
                "无法安全停止 Windows Codex 进程：{}",
                windows_stop_failure_summary(&remaining),
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(any(windows, test))]
pub(super) fn windows_stop_survivors(
    expected_creation_times: &HashMap<u32, Option<u64>>,
    current: &[(u32, String, Option<u64>)],
    targets: &HashSet<u32>,
) -> Vec<(u32, String, Option<u64>)> {
    current
        .iter()
        .filter(|(process_id, _, creation_time)| {
            targets.contains(process_id)
                && expected_creation_times
                    .get(process_id)
                    .is_some_and(|expected| {
                        process_creation_identity_matches(*expected, *creation_time)
                    })
        })
        .map(|(process_id, exe_file, _)| {
            // Retry termination must retain the identity captured before the
            // first attempt. A timestamp learned only after that attempt could
            // belong to a different process that has reused the target pid.
            let expected_creation_time = expected_creation_times.get(process_id).copied().flatten();
            (*process_id, exe_file.clone(), expected_creation_time)
        })
        .collect()
}

#[cfg(any(windows, test))]
pub(super) fn windows_stop_failure_summary(remaining: &[(u32, String, Option<u64>)]) -> String {
    const MAX_LISTED: usize = 5;
    let listed = remaining
        .iter()
        .take(MAX_LISTED)
        .map(|(process_id, exe_file, _)| format!("{exe_file}({process_id})"))
        .collect::<Vec<_>>()
        .join("、");
    if remaining.len() > MAX_LISTED {
        format!(
            "{} 个进程仍在运行：{listed} 等共 {} 个",
            remaining.len(),
            remaining.len()
        )
    } else {
        format!("{} 个进程仍在运行：{listed}", remaining.len())
    }
}

#[cfg(test)]
mod compatibility_tests {
    #[test]
    fn desktop_handoff_is_scoped_to_new_children_of_the_launched_install() {
        let app_dir = Path::new(r"C:\Users\tester\Codex\app");
        let launcher = WindowsDesktopProcessIdentity {
            process_id: 19248,
            executable_path: app_dir.join("Codex.exe"),
            creation_time: 1000,
            session_id: Some(1),
        };
        let main_path = app_dir.join("ChatGPT.exe");
        let cli_path = app_dir.join("resources").join("codex.exe");
        let other_path = Path::new(r"C:\OtherCodex\ChatGPT.exe");
        let main = (3684, 19248, Some(main_path.as_path()), Some(1001), Some(1));
        for excluded in [
            (36584, 19248, Some(cli_path.as_path()), Some(1001), Some(1)),
            (3684, 10, Some(main_path.as_path()), Some(1001), Some(1)),
            (3684, 19248, Some(main_path.as_path()), Some(999), Some(1)),
            (3684, 19248, Some(main_path.as_path()), Some(1001), Some(2)),
            (3684, 19248, Some(main_path.as_path()), Some(1001), None),
            (3684, 19248, Some(other_path), Some(1001), Some(1)),
            (3684, 19248, Some(main_path.as_path()), None, Some(1)),
        ] {
            assert!(windows_desktop_successors(&launcher, [excluded]).is_empty());
        }
        assert_eq!(
            windows_desktop_successors(&launcher, [main]),
            [(3684, 1001)]
        );
        let unknown_session = WindowsDesktopProcessIdentity {
            session_id: None,
            ..launcher
        };
        assert!(windows_desktop_successors(&unknown_session, [main]).is_empty());
        assert!(is_desktop_main_arguments(["--remote-debugging-port=12345"]));
        assert!(!is_desktop_main_arguments(["--type=renderer"]));
        assert!(!is_desktop_main_arguments(["--type", "gpu-process"]));
        assert!(!is_desktop_main_arguments(["--crashpad-handler"]));
    }

    #[cfg(windows)]
    #[test]
    fn desktop_process_query_excludes_electron_helpers() {
        for (argument, expected_main) in [
            ("--type=renderer", false),
            ("--crashpad-handler", false),
            ("--remote-debugging-port=12345", true),
        ] {
            let mut child = std::process::Command::new("cmd")
                .args(["/d", "/c", "set /p value=", argument])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let process = WindowsStartupProcess::open(child.id()).unwrap();
            let result = process.is_desktop_main_process();
            child.kill().unwrap();
            child.wait().unwrap();
            assert_eq!(result.unwrap(), expected_main);
        }
    }
    use super::*;

    #[test]
    fn tray_cleanup_requires_a_known_idle_session() {
        let app_dir = Path::new(r"C:\Apps\Codex");
        assert!(windows_codex_tray_cleanup_is_safe(app_dir, Some(1), []));
        assert!(!windows_codex_tray_cleanup_is_safe(app_dir, None, []));
        assert!(windows_codex_tray_cleanup_is_safe(
            app_dir,
            Some(1),
            [
                (
                    Some(1),
                    "notepad.exe",
                    Some(Path::new(r"C:\Windows\notepad.exe"))
                ),
                (None, "unrelated.exe", None),
            ],
        ));
    }

    #[test]
    fn tray_cleanup_blocks_codex_names_from_either_process_query() {
        let app_dir = Path::new(r"C:\Apps\Codex");
        for session in [Some(1), None] {
            for (name, path) in [
                ("Codex.exe", None),
                ("CHATGPT.EXE", None),
                ("Codex.exe", Some(Path::new(r"D:\OtherInstall\Codex.exe"))),
                (
                    "ChatGPT.exe",
                    Some(Path::new(r"D:\OtherInstall\ChatGPT.exe")),
                ),
                (
                    "unrelated.exe",
                    Some(Path::new(r"D:\OtherInstall\CODEX.EXE")),
                ),
                (
                    "codex-windows-sandbox-service.exe",
                    Some(Path::new(r"D:\OtherInstall\ChatGPT.exe")),
                ),
                (
                    "Codex.exe",
                    Some(Path::new(
                        r"D:\OtherInstall\codex-windows-sandbox-service.exe",
                    )),
                ),
                (
                    "ChatGPT.exe",
                    Some(Path::new(r"D:\OtherInstall\unrelated.exe")),
                ),
            ] {
                assert!(
                    !windows_codex_tray_cleanup_is_safe(app_dir, Some(1), [(session, name, path)]),
                    "unexpected cleanup permission: {session:?}, {name}, {path:?}",
                );
            }
        }
    }

    #[test]
    fn tray_cleanup_blocks_selected_install_helpers() {
        let app_dir = Path::new(r"C:\Apps\Codex");
        for session in [Some(1), None] {
            for name in [
                "node.exe",
                "ordinary-service.exe",
                "codex-windows-sandbox-service.exe",
            ] {
                assert!(!windows_codex_tray_cleanup_is_safe(
                    app_dir,
                    Some(1),
                    [(
                        session,
                        name,
                        Some(Path::new(r"c:/apps/codex/resources/node.exe"))
                    )],
                ));
            }
        }
    }

    #[test]
    fn tray_cleanup_does_not_affect_other_login_sessions() {
        let app_dir = Path::new(r"C:\Apps\Codex");
        assert!(windows_codex_tray_cleanup_is_safe(
            app_dir,
            Some(1),
            [
                (Some(2), "Codex.exe", None),
                (
                    Some(2),
                    "ChatGPT.exe",
                    Some(Path::new(r"D:\OtherInstall\ChatGPT.exe"))
                ),
                (
                    Some(0),
                    "node.exe",
                    Some(Path::new(r"C:\Apps\Codex\resources\node.exe"))
                ),
            ],
        ));
    }

    #[test]
    fn tray_cleanup_exempts_known_system_services() {
        let app_dir = Path::new(r"C:\Apps\Codex");
        for name in WINDOWS_CODEX_SERVICE_EXECUTABLE_NAMES {
            let path = app_dir.join("resources").join(name.to_ascii_uppercase());
            for session in [Some(1), None] {
                for path in [Some(path.as_path()), None] {
                    assert!(windows_codex_tray_cleanup_is_safe(
                        app_dir,
                        Some(1),
                        [(session, *name, path)],
                    ));
                }
            }
        }
    }

    #[test]
    fn tray_cleanup_blocks_new_codex_after_a_stopped_pid_is_reused() {
        let process_id = 42;
        let current = [(process_id, "Codex.exe".to_string(), Some(200))];
        assert!(
            windows_stop_survivors(
                &HashMap::from([(process_id, Some(100))]),
                &current,
                &HashSet::from([process_id]),
            )
            .is_empty()
        );
        assert!(!windows_codex_tray_cleanup_is_safe(
            Path::new(r"C:\Apps\Codex"),
            Some(1),
            [(
                Some(1),
                current[0].1.as_str(),
                Some(Path::new(r"D:\OtherInstall\Codex.exe"))
            )],
        ));
    }

    #[test]
    fn process_cleanup_refuses_other_installations_before_stopping_anything() {
        let selected = Path::new(r"C:\Apps\Codex");
        let owned = WindowsCodexInstance {
            process_id: 10,
            executable_path: selected.join("Codex.exe"),
        };
        assert!(ensure_selected_windows_instances(selected, std::slice::from_ref(&owned)).is_ok());
        for path in [r"D:\Apps\Codex\Codex.exe", r"C:\Apps\CodexBeta\Codex.exe"] {
            let unrelated = WindowsCodexInstance {
                process_id: 11,
                executable_path: path.into(),
            };
            assert!(
                ensure_selected_windows_instances(selected, &[owned.clone(), unrelated]).is_err()
            );
        }
    }

    // 【自动化测试】启动 - 单实例锁：任何安装目录的 Codex 实例都要在启动前识别
    #[test]
    fn codex_instances_are_found_across_installs_but_not_the_chatgpt_app() {
        let app_dir =
            Path::new(r"C:\Program Files\WindowsApps\OpenAI.Codex_26.903.0_x64__2p2nqsd0c76g0\app");
        let store_codex = Path::new(
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.903.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
        );
        let older_store = Path::new(
            r"C:\Program Files\WindowsApps\OpenAI.CodexBeta_26.901.0_x64__2p2nqsd0c76g0\app\Codex.exe",
        );
        let standalone = Path::new(r"C:\Users\kim\AppData\Local\Programs\Codex\ChatGPT.exe");
        let standalone_bin = Path::new(r"C:\Users\kim\AppData\Local\OpenAI\Codex\bin\Codex.exe");
        let chatgpt_app = Path::new(
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2.3_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
        );
        let chatgpt_in_codex_user =
            Path::new(r"C:\Users\codex\AppData\Local\Programs\ChatGPT\ChatGPT.exe");
        let helper = Path::new(
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.903.0_x64__2p2nqsd0c76g0\app\resources\codex.exe",
        );
        let instances = windows_codex_instances_from_snapshot(
            app_dir,
            [
                (10, Some(store_codex)),
                (11, Some(older_store)),
                (12, Some(standalone)),
                (13, Some(standalone_bin)),
                (14, Some(chatgpt_app)),
                (15, Some(chatgpt_in_codex_user)),
                (16, Some(helper)),
                (17, None),
                (std::process::id(), Some(standalone_bin)),
            ],
        );
        let process_ids = instances
            .iter()
            .map(|instance| instance.process_id)
            .collect::<Vec<_>>();
        // 16 is the bundled CLI below `app\resources` and 13 is a launcher under
        // `OpenAI\Codex\bin`: the lock belongs to the directory a Codex install
        // resolves to, not to every binary that happens to sit in a `bin`.
        assert_eq!(process_ids, vec![10, 11, 12]);
        assert_eq!(instances[0].executable_path, store_codex);
    }

    // 【自动化测试】启动 - 单实例锁：第三方工具自带的同名 CLI 不能被当成桌面实例
    #[test]
    fn third_party_cli_copies_are_not_codex_instances() {
        let app_dir = Path::new(
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.915.4065.0_x64__2p2nqsd0c76g0\app",
        );
        // The editor extension keeps the CLI in its own `bin` directory, one
        // level deeper than any launcher, which is where the old
        // `name == "codex.exe"` rule dragged it into the stop list.
        let extension_cli = Path::new(
            r"C:\Users\27252\.vscode\extensions\openai.chatgpt-26.908.40401-win32-x64\bin\windows-x86_64\codex.exe",
        );
        let extension_cli_other_drive =
            Path::new(r"D:\tools\openai.chatgpt\bin\windows-x86_64\codex.exe");
        let npm_cli =
            Path::new(r"C:\Users\27252\AppData\Roaming\npm\node_modules\codex\bin\codex.exe");
        let user_profile_codex = Path::new(r"C:\Users\codex\bin\codex.exe");
        let instances = windows_codex_instances_from_snapshot(
            app_dir,
            [
                (20, Some(extension_cli)),
                (21, Some(extension_cli_other_drive)),
                (22, Some(npm_cli)),
                (23, Some(user_profile_codex)),
            ],
        );
        assert!(instances.is_empty(), "unexpected instances: {instances:?}");
    }

    // 【自动化测试】启动 - 单实例锁：主程序名或安装目录布局任一变化都不能漏掉桌面实例
    #[test]
    fn codex_launchers_are_recognised_in_every_known_install_layout() {
        let app_dir = Path::new(r"C:\Codex");
        let standalone = Path::new(r"C:\Codex\Codex.exe");
        let standalone_chatgpt = Path::new(r"C:\Codex\ChatGPT.exe");
        let packaged_standalone = Path::new(r"C:\Users\kim\AppData\Local\OpenAI\Codex\Codex.exe");
        let store_app = Path::new(
            r"C:\Program Files\WindowsApps\OpenAI.CodexBeta_26.901.0_x64__2p2nqsd0c76g0\app\ChatGPT.exe",
        );
        let instances = windows_codex_instances_from_snapshot(
            app_dir,
            [
                (30, Some(standalone)),
                (31, Some(standalone_chatgpt)),
                (32, Some(packaged_standalone)),
                (33, Some(store_app)),
            ],
        );
        let process_ids = instances
            .iter()
            .map(|instance| instance.process_id)
            .collect::<Vec<_>>();
        assert_eq!(process_ids, vec![30, 31, 32, 33]);
    }

    // 【自动化测试】Windows 清理 - 会话 0 的系统服务不属于 Codey 可停止的 Codex 进程
    #[test]
    fn processes_outside_the_desktop_session_are_not_cleanup_targets() {
        assert!(windows_process_in_session(Some(1), Some(1)));
        assert!(!windows_process_in_session(Some(0), Some(1)));
        assert!(!windows_process_in_session(Some(2), Some(1)));
        assert!(windows_process_in_session(None, Some(1)));
        assert!(windows_process_in_session(Some(0), None));
    }

    // 【自动化测试】Windows 清理 - 沙箱服务的 session id 读不到时，按可执行文件名也不能进停止集合
    #[test]
    fn codex_service_executables_are_not_cleanup_targets() {
        let app_dir = Path::new(r"E:\Agent_tools\Codex_gpt\app");
        for executable in [
            r"resources\codex-windows-sandbox-service.exe",
            r"resources\Codex-Windows-Sandbox-Service.EXE",
            r"resources\codex-windows-sandbox-setup.exe",
            "elevation_service.exe",
            "elevated_tracing_service.exe",
        ] {
            let path = app_dir.join(executable);
            assert!(
                windows_owned_process_ids_from_snapshot(
                    app_dir,
                    None,
                    [(10, 4, Some(path.as_path()))],
                )
                .is_empty(),
                "unexpected cleanup target: {executable}",
            );
            assert!(
                windows_codex_instances_from_snapshot(app_dir, [(10, Some(path.as_path()))])
                    .is_empty(),
                "unexpected desktop instance: {executable}",
            );
        }
        for executable in [
            "Codex.exe",
            "ChatGPT.exe",
            r"resources\Codex.exe",
            r"resources\ChatGPT.exe",
            r"resources\node.exe",
            r"resources\rg.exe",
            r"resources\codex-command-runner.exe",
            r"resources\codex-code-mode-host.exe",
            r"resources\extension-host.exe",
            r"resources\tectonic.exe",
            r"resources\winpty-agent.exe",
            "chrome_proxy.exe",
            "notification_helper.exe",
            r"resources\ordinary-service.exe",
        ] {
            let path = app_dir.join(executable);
            assert_eq!(
                windows_owned_process_ids_from_snapshot(
                    app_dir,
                    None,
                    [(10, 4, Some(path.as_path()))],
                ),
                HashSet::from([10]),
                "missing cleanup target: {executable}",
            );
        }
    }

    // 【自动化测试】Windows 清理 - 沙箱服务挂为子孙也要跳过，且不能借它把它的子进程桥接进来
    #[test]
    fn codex_service_executables_do_not_extend_cleanup_targets() {
        let app_dir = Path::new(r"E:\Agent_tools\Codex_gpt\app");
        let codex = app_dir.join("Codex.exe");
        let service = app_dir.join(r"resources\codex-windows-sandbox-service.exe");
        let mut process_ids = windows_owned_process_ids_from_snapshot(
            app_dir,
            None,
            [
                (10, 4, Some(codex.as_path())),
                (11, 10, Some(service.as_path())),
                (12, 11, None),
                (13, 10, None),
            ],
        );
        assert_eq!(process_ids, HashSet::from([10, 13]));

        let outside_service = Path::new(r"D:\Shared\codex-windows-sandbox-service.exe");
        windows_extend_tracked_descendants_from_snapshot(
            &mut process_ids,
            [
                (14, 10, Some(outside_service)),
                (15, 14, None),
                (16, 13, None),
            ],
        );
        assert_eq!(process_ids, HashSet::from([10, 13, 16]));
    }

    #[test]
    fn descendant_discovery_ignores_a_reused_parent_after_it_exits() {
        let expected = HashMap::from([(10, Some(1)), (11, Some(2))]);
        for replacement_exists in [true, false] {
            let mut current = vec![
                (11, 10, None, Some(2)),
                (12, 11, None, Some(3)),
                (90, 10, None, Some(100)),
            ];
            if replacement_exists {
                current.push((10, 4, None, Some(99)));
            }
            assert_eq!(
                windows_discover_tracked_descendants_from_snapshot(&expected, current),
                HashSet::from([11, 12]),
                "replacement_exists={replacement_exists}",
            );
        }
    }

    #[test]
    fn descendant_discovery_requires_a_verified_parent_identity() {
        for (expected, actual) in [(None, None), (None, Some(1)), (Some(1), None)] {
            assert!(
                windows_discover_tracked_descendants_from_snapshot(
                    &HashMap::from([(10, expected)]),
                    [(10, 4, None, actual), (11, 10, None, Some(2))],
                )
                .is_empty(),
                "expected={expected:?}, actual={actual:?}",
            );
        }
    }

    #[test]
    fn descendant_discovery_checks_creation_order_through_new_generations() {
        let service = Path::new(r"C:\Shared\codex-windows-sandbox-service.exe");
        assert_eq!(
            windows_discover_tracked_descendants_from_snapshot(
                &HashMap::from([(10, Some(100))]),
                [
                    (10, 4, None, Some(100)),
                    (11, 10, None, Some(200)),
                    (12, 11, None, Some(50)),
                    (13, 11, None, None),
                    (14, 13, None, Some(300)),
                    (15, 11, None, Some(250)),
                    (16, 11, Some(service), Some(250)),
                    (17, 16, None, Some(300)),
                ],
            ),
            HashSet::from([10, 11, 13, 15]),
        );
    }

    #[test]
    fn descendant_discovery_does_not_retrust_changed_or_unknown_identities() {
        for expected_child_creation_time in [None, Some(2)] {
            let expected = HashMap::from([(10, Some(1)), (11, expected_child_creation_time)]);
            assert_eq!(
                windows_discover_tracked_descendants_from_snapshot(
                    &expected,
                    [
                        (10, 4, None, Some(1)),
                        (11, 10, None, Some(99)),
                        (12, 11, None, Some(100)),
                    ],
                ),
                HashSet::from([10]),
            );
            let survivors = windows_stop_survivors(
                &expected,
                &[(11, "worker.exe".into(), Some(99))],
                &expected.keys().copied().collect(),
            );
            if expected_child_creation_time.is_none() {
                assert_eq!(survivors, vec![(11, "worker.exe".into(), None)]);
            } else {
                assert!(survivors.is_empty());
            }
        }
    }

    #[test]
    fn codex_instance_summary_lists_a_few_processes() {
        let instances = (1..=4)
            .map(|process_id| WindowsCodexInstance {
                process_id,
                executable_path: std::path::PathBuf::from(r"C:\Codex\Codex.exe"),
            })
            .collect::<Vec<_>>();
        let summary = windows_codex_instances_summary(&instances);
        assert!(summary.starts_with("PID 1（C:\\Codex\\Codex.exe）、PID 2"));
        assert!(summary.ends_with(" 等 4 个进程"));
        assert!(!windows_codex_instances_summary(&instances[..2]).contains("等"));
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn graceful_cleanup_captures_descendants_and_waits_for_native_shutdown() {
        let app_dir = Path::new(r"C:\CodeyTestApp");
        let root = codey_runtime_core::WindowsProcessInfo {
            process_id: 10,
            parent_process_id: 4,
            exe_file: "Codex.exe".to_string(),
            executable_path: Some(app_dir.join("Codex.exe")),
            creation_time: Some(1),
            session_id: None,
        };
        let child = codey_runtime_core::WindowsProcessInfo {
            process_id: 11,
            parent_process_id: root.process_id,
            executable_path: Some(r"C:\Other\worker.exe".into()),
            creation_time: Some(2),
            ..root.clone()
        };
        let started = tokio::time::Instant::now();
        let snapshots = std::cell::Cell::new(0);
        terminate_windows_codex_processes_with_snapshot(
            app_dir,
            Some(root.process_id),
            Duration::from_secs(1),
            || {
                snapshots.set(snapshots.get() + 1);
                Ok(match snapshots.get() {
                    1 => vec![root.clone(), child.clone()],
                    _ if started.elapsed() < Duration::from_secs(5) => {
                        vec![codey_runtime_core::WindowsProcessInfo {
                            parent_process_id: 0,
                            ..child.clone()
                        }]
                    }
                    _ => Vec::new(),
                })
            },
            async {
                assert_eq!(snapshots.get(), 1);
                true
            },
            |_, _, _| panic!("normal exit must not terminate processes"),
        )
        .await
        .unwrap();
        assert!(started.elapsed() >= Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn graceful_cleanup_tracks_orphans_and_new_descendants_through_fallback() {
        let app_dir = Path::new(r"C:\CodeyTestApp");
        let root = codey_runtime_core::WindowsProcessInfo {
            process_id: 10,
            parent_process_id: 4,
            exe_file: "Codex.exe".to_string(),
            executable_path: Some(app_dir.join("Codex.exe")),
            creation_time: Some(1),
            session_id: None,
        };
        let child = codey_runtime_core::WindowsProcessInfo {
            process_id: 11,
            parent_process_id: root.process_id,
            executable_path: Some(r"C:\Other\worker.exe".into()),
            creation_time: Some(2),
            ..root.clone()
        };
        let grandchild = codey_runtime_core::WindowsProcessInfo {
            process_id: 12,
            parent_process_id: child.process_id,
            creation_time: Some(3),
            ..child.clone()
        };
        for (force_succeeds, replacement_exists) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let started = tokio::time::Instant::now();
            let snapshots = std::cell::Cell::new(0);
            let terminated = std::cell::RefCell::new(HashSet::new());
            let result = terminate_windows_codex_processes_with_snapshot(
                app_dir,
                Some(root.process_id),
                Duration::from_millis(100),
                || {
                    snapshots.set(snapshots.get() + 1);
                    if snapshots.get() == 1 {
                        return Ok(vec![root.clone(), child.clone()]);
                    }
                    let mut remaining = vec![codey_runtime_core::WindowsProcessInfo {
                        process_id: 90,
                        parent_process_id: root.process_id,
                        creation_time: Some(100),
                        ..grandchild.clone()
                    }];
                    if replacement_exists {
                        remaining.push(codey_runtime_core::WindowsProcessInfo {
                            creation_time: Some(99),
                            ..root.clone()
                        });
                    }
                    for process in [&child, &grandchild] {
                        if !force_succeeds || !terminated.borrow().contains(&process.process_id) {
                            remaining.push(codey_runtime_core::WindowsProcessInfo {
                                parent_process_id: if snapshots.get() == 2 {
                                    process.parent_process_id
                                } else {
                                    0
                                },
                                ..process.clone()
                            });
                        }
                    }
                    Ok(remaining)
                },
                async { true },
                |process_id, _, creation_time| {
                    assert!(started.elapsed() >= WINDOWS_CODEX_GRACEFUL_STOP_TIMEOUT);
                    assert_ne!(process_id, root.process_id, "reused PID must be left alone");
                    assert_ne!(
                        process_id, 90,
                        "children of a reused PID must be left alone"
                    );
                    assert_eq!(creation_time, Some(u64::from(process_id - 9)));
                    terminated.borrow_mut().insert(process_id);
                    force_succeeds
                },
            )
            .await;
            assert_eq!(result.is_ok(), force_succeeds, "{result:?}");
            assert_eq!(*terminated.borrow(), HashSet::from([11, 12]));
            if let Err(error) = result {
                assert!(
                    error
                        .to_string()
                        .contains("无法安全停止 Windows Codex 进程")
                );
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test(start_paused = true)]
    async fn failed_graceful_request_keeps_immediate_children_first_cleanup() {
        let app_dir = Path::new(r"C:\CodeyTestApp");
        let root = codey_runtime_core::WindowsProcessInfo {
            process_id: 10,
            parent_process_id: 4,
            exe_file: "Codex.exe".to_string(),
            executable_path: Some(app_dir.join("Codex.exe")),
            creation_time: Some(1),
            session_id: None,
        };
        let child = codey_runtime_core::WindowsProcessInfo {
            process_id: 11,
            parent_process_id: root.process_id,
            creation_time: Some(2),
            ..root.clone()
        };
        let started = tokio::time::Instant::now();
        let snapshots = std::cell::Cell::new(0);
        let terminated = std::cell::RefCell::new(Vec::new());
        terminate_windows_codex_processes_with_snapshot(
            app_dir,
            Some(root.process_id),
            Duration::from_secs(1),
            || {
                snapshots.set(snapshots.get() + 1);
                Ok(if snapshots.get() == 1 {
                    vec![root.clone(), child.clone()]
                } else {
                    Vec::new()
                })
            },
            async {
                assert_eq!(snapshots.get(), 1);
                false
            },
            |process_id, path, creation_time| {
                assert_eq!(started.elapsed(), Duration::ZERO);
                assert_eq!(path, root.executable_path.as_deref());
                assert_eq!(creation_time, Some(u64::from(process_id - 9)));
                terminated.borrow_mut().push(process_id);
                true
            },
        )
        .await
        .unwrap();
        assert_eq!(*terminated.borrow(), vec![11, 10]);
    }

    #[cfg(windows)]
    #[test]
    fn store_process_handle_retains_exit_code_after_child_is_reaped() {
        use std::io::Write;
        for code in [37, 259] {
            let mut child = std::process::Command::new("cmd")
                .args(["/d", "/c", &format!("set /p value= & exit /b {code}")])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let process = WindowsStartupProcess::open(child.id()).unwrap();
            assert_eq!(process.exit_code().unwrap(), None);
            child.stdin.take().unwrap().write_all(b"done\r\n").unwrap();
            child.wait().unwrap();
            drop(child);
            // 259 is STILL_ACTIVE only for a running process; it is also a valid exit code.
            assert_eq!(process.exit_code().unwrap(), Some(code));
        }
    }

    // Known services stay outside cleanup even if a stale root PID names one.
    #[cfg(windows)]
    #[tokio::test]
    async fn cleanup_snapshot_with_only_codex_service_succeeds() {
        let app_dir = Path::new(r"C:\CodeyTestApp");
        let service = codey_runtime_core::WindowsProcessInfo {
            process_id: u32::MAX,
            parent_process_id: 4,
            exe_file: "codex-windows-sandbox-service.exe".to_string(),
            executable_path: Some(app_dir.join(r"resources\codex-windows-sandbox-service.exe")),
            creation_time: Some(1),
            session_id: None,
        };
        for (executable_path, process_id) in [
            (service.executable_path.clone(), None),
            (service.executable_path.clone(), Some(service.process_id)),
            (None, Some(service.process_id)),
        ] {
            let service = codey_runtime_core::WindowsProcessInfo {
                executable_path,
                ..service.clone()
            };
            let mut calls = 0;
            let result = terminate_windows_codex_processes_with_snapshot(
                app_dir,
                process_id,
                Duration::ZERO,
                || {
                    calls += 1;
                    Ok(vec![service.clone()])
                },
                async { false },
                terminate_windows_codex_process_if_matches,
            )
            .await;
            assert!(result.is_ok(), "{result:?}");
            assert_eq!(calls, 2);
        }
    }

    // 已捕获的未知身份后代仍阻止误报成功；父进程退出后才出现的 PID 关系不授予所有权。
    #[cfg(windows)]
    #[tokio::test]
    async fn cleanup_snapshot_filters_unreadable_services_but_keeps_other_descendants() {
        let app_dir = Path::new(r"C:\CodeyTestApp");
        let root = codey_runtime_core::WindowsProcessInfo {
            process_id: u32::MAX - 2,
            parent_process_id: 4,
            exe_file: "Codex.exe".to_string(),
            executable_path: Some(app_dir.join("Codex.exe")),
            creation_time: None,
            session_id: None,
        };
        for (exe_file, expected_success) in [
            ("Codex-Windows-Sandbox-Service.EXE", true),
            ("ordinary-service.exe", false),
        ] {
            let descendant = codey_runtime_core::WindowsProcessInfo {
                process_id: u32::MAX - 1,
                parent_process_id: root.process_id,
                exe_file: exe_file.to_string(),
                executable_path: None,
                ..root.clone()
            };
            let child = codey_runtime_core::WindowsProcessInfo {
                process_id: u32::MAX,
                parent_process_id: descendant.process_id,
                exe_file: "worker.exe".to_string(),
                ..descendant.clone()
            };
            for present_initially in [true, false] {
                let mut calls = 0;
                let result = terminate_windows_codex_processes_with_snapshot(
                    app_dir,
                    Some(root.process_id),
                    Duration::ZERO,
                    || {
                        calls += 1;
                        let mut processes = vec![descendant.clone(), child.clone()];
                        if calls == 1 {
                            if !present_initially {
                                processes.clear();
                            }
                            processes.push(root.clone());
                        }
                        Ok(processes)
                    },
                    async { false },
                    terminate_windows_codex_process_if_matches,
                )
                .await;
                assert_eq!(
                    result.is_ok(),
                    expected_success || !present_initially,
                    "{exe_file}, present_initially={present_initially}: {result:?}",
                );
                assert_eq!(calls, 2);
            }
        }
    }

    // 【自动化测试】Windows 清理 - 初始或确认快照失败不得报告清理成功
    #[cfg(windows)]
    #[tokio::test]
    async fn cleanup_snapshot_failure_is_not_success() {
        for fail_on in [1, 2] {
            let mut calls = 0;
            let result = terminate_windows_codex_processes_with_snapshot(
                Path::new(r"C:\CodeyTestMissingApp"),
                None,
                Duration::ZERO,
                || {
                    calls += 1;
                    if calls == fail_on {
                        anyhow::bail!("snapshot unavailable")
                    }
                    Ok(Vec::new())
                },
                async { false },
                terminate_windows_codex_process_if_matches,
            )
            .await;
            assert!(format!("{:#}", result.unwrap_err()).contains("snapshot unavailable"));
            assert_eq!(calls, fail_on);
        }
    }

    #[test]
    fn windows_package_identity_is_scoped_to_the_codex_package() {
        for entry in [
            "",
            "app",
            "bin",
            "current",
            r"versions\current",
            r"VERSIONS\CURRENT",
        ] {
            let app_dir = format!(
                r"C:\Program Files\WindowsApps\OpenAI.Codex_26.901.20858.0_x64__2p2nqsd0c76g0\{entry}"
            );
            assert_eq!(
                windows_package_full_name(Path::new(&app_dir)).as_deref(),
                Some("OpenAI.Codex_26.901.20858.0_x64__2p2nqsd0c76g0"),
                "{entry}"
            );
        }
        assert!(
            windows_package_full_name(Path::new(
                r"C:\Program Files\WindowsApps\Other.App_1.2.3.4_x64__2p2nqsd0c76g0\app"
            ))
            .is_none()
        );
    }

    #[test]
    fn windows_codex_environment_keeps_the_prepared_config_home() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("自定义 配置").join(".codex");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), "model = 'custom-model'\n").unwrap();
        let environment = windows_codex_launch_environment(
            &[
                ("CODEY_TEST_WRAPPER".into(), "enabled".into()),
                ("Codex_Home".into(), "stale-home".into()),
                ("CODEX_HOME".into(), "another-home".into()),
            ],
            &home,
        )
        .unwrap();
        let homes = environment
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("CODEX_HOME"))
            .map(|(_, value)| value.as_str())
            .collect::<Vec<_>>();
        assert_eq!(homes, vec![home.to_str().unwrap()]);
        assert_eq!(
            std::fs::read_to_string(Path::new(homes[0]).join("config.toml")).unwrap(),
            "model = 'custom-model'\n"
        );
        assert!(environment.contains(&("CODEY_TEST_WRAPPER".into(), "enabled".into())));
        assert!(environment.contains(&(
            "CODEX_ELECTRON_ENABLE_WINDOWS_COMPUTER_USE".into(),
            "1".into()
        )));
    }

    #[test]
    fn windows_codex_environment_resolves_relative_home_before_activation() {
        let relative = Path::new("relative-codex-home");
        let environment = windows_codex_launch_environment(&[], relative).unwrap();
        let home = Path::new(&environment[0].1);
        assert!(home.is_absolute());
        assert_eq!(home, std::env::current_dir().unwrap().join(relative));
    }

    #[test]
    fn windows_custom_codex_home_requires_environment_delivery() {
        use std::ffi::OsStr;

        for value in [None, Some(OsStr::new("")), Some(OsStr::new("  "))] {
            assert!(!requires_codex_home_environment(value));
        }
        for value in [r"D:\Codex 配置", "relative-codex-home"] {
            assert!(requires_codex_home_environment(Some(OsStr::new(value))));
        }
    }

    #[test]
    fn windows_store_delivers_optional_wrapper_and_custom_home_environments() {
        use std::ffi::OsStr;

        for home in [None, Some(OsStr::new("")), Some(OsStr::new("  "))] {
            assert!(!windows_packaged_launch_needs_environment(&[], home));
            // Even an optional wrapper must be delivered when Inspector exists,
            // so its confirmation remains available if Inspector fails.
            assert!(windows_packaged_launch_needs_environment(
                &[("CODEX_CLI_PATH".into(), "Codey.exe".into())],
                home,
            ));
        }
        assert!(windows_packaged_launch_needs_environment(
            &[],
            Some(OsStr::new("relative-home")),
        ));
    }

    #[test]
    fn windows_activation_fallback_requires_optional_environment_and_confirmed_cleanup() {
        let stopped = recovery::recoverable("environment unavailable");
        assert!(windows_can_fallback_to_activation(false, &stopped));
        assert!(!windows_can_fallback_to_activation(true, &stopped));
        assert!(!windows_can_fallback_to_activation(
            false,
            &WindowsPackageChanged.into()
        ));
        let unconfirmed = startup_activation_error_after_cleanup(
            recovery::recoverable("environment unavailable"),
            Err(anyhow::anyhow!("process still running")),
            Ok(()),
        );
        assert!(!windows_can_fallback_to_activation(false, &unconfirmed));
    }

    #[test]
    fn cleaned_activation_failure_preserves_package_retry_and_native_recovery() {
        let error =
            startup_activation_error_after_cleanup(WindowsPackageChanged.into(), Ok(()), Ok(()));
        assert!(error.is::<WindowsPackageChanged>());
        assert!(error.is::<recovery::IntegrationFailure>());
        let error = startup_activation_error_after_cleanup(
            error,
            Ok(()),
            Err(anyhow::anyhow!("cleanup failed")),
        );
        assert!(!error.is::<WindowsPackageChanged>());
        assert!(!error.is::<recovery::IntegrationFailure>());
    }

    #[cfg(windows)]
    #[test]
    fn cleaned_activation_failure_preserves_hresult() {
        let native = windows::core::Error::from(
            windows::Win32::Foundation::E_APPLICATION_ACTIVATION_TIMED_OUT,
        );
        let error = startup_activation_error_after_cleanup(native.into(), Ok(()), Ok(()));
        assert!(error.is::<windows::core::Error>());
        assert!(error.is::<recovery::IntegrationFailure>());
    }
}
