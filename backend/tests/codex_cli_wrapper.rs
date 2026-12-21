#![cfg(any(windows, target_os = "macos"))]

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::process::{Child, Command};

fn wrapper_command(home: &Path, target: &Path, port: u16, overrides: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_codey"));
    command
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", home)
        .env("APPDATA", home)
        .env("CODEX_HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("CODEX_CLI_PATH", "must-not-leak")
        .env("CODEY_CODEX_CLI_WRAPPER_TARGET", target)
        .env("CODEY_CODEX_CLI_WRAPPER_OVERRIDES", overrides)
        .env("CODEY_CODEX_CLI_WRAPPER_PORT", port.to_string())
        .env("CODEY_CODEX_CLI_WRAPPER_TOKEN", "audit-token")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    command
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn detached_browser_cli_uses_saved_target_without_wrapper_environment() {
    use std::os::unix::fs::PermissionsExt;
    const CHILD_ENV: &str = "CODEY_TEST_DETACHED_CLI_CHILD";
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        // A regression must fail this test, never enter the real desktop lifecycle.
        assert!(codey_lib::run_codex_cli_wrapper_if_requested().unwrap());
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let app = temp.path().join("Codex.app");
    let target = app.join("Contents/Resources/codex");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 17\n").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config = temp
        .path()
        .join("Library/Application Support/com.Codey.Codey/config.json");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        serde_json::json!({"codexAppPath": app}).to_string(),
    )
    .unwrap();
    let prefix = [
        "--exact",
        "detached_browser_cli_uses_saved_target_without_wrapper_environment",
        "--",
    ];
    for cli_args in [
        vec!["sandbox", "macos", "--", "node", "argument with spaces"],
        vec![
            "app-server",
            "--analytics-default-enabled",
            "-c",
            "model=\"browser-model\"",
        ],
    ] {
        let args = [&prefix[..], &cli_args[..]].concat();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .env_clear()
            .env("HOME", temp.path())
            .env("CODEX_HOME", temp.path())
            .env("PATH", "/usr/bin:/bin")
            .env("CODEX_CLI_PATH", env!("CARGO_BIN_EXE_codey"))
            .env(CHILD_ENV, "1")
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(5), command.output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .ends_with(&format!("{}\n", args.join("\n")))
        );
    }
}

async fn handshake(listener: TcpListener, child: &mut Child) -> Vec<u8> {
    let result = tokio::time::timeout(Duration::from_secs(5), async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        stream.take(8193).read_to_end(&mut bytes).await.unwrap();
        bytes
    })
    .await;
    if result.is_err() {
        let _ = child.kill().await;
    }
    result.expect("the wrapper must report launch success or failure before the deadline")
}

#[tokio::test]
async fn managed_app_server_never_starts_without_its_runtime_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("unused-cli");
    std::fs::write(&target, "must not execute").unwrap();
    let mut command = wrapper_command(temp.path(), &target, 0, "[]");
    command
        .env_remove("CODEY_CODEX_CLI_WRAPPER_OVERRIDES")
        .arg("app-server");
    let output = tokio::time::timeout(Duration::from_secs(5), command.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("缺少本次启动配置"));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn router_wrapper_rewrites_stdin_without_inspector_and_preserves_exec_exit_status() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::AsyncWriteExt;
    let temp = tempfile::tempdir().unwrap();
    rusqlite::Connection::open(temp.path().join("state_5.sqlite"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE threads (id TEXT, model_provider TEXT);
             INSERT INTO threads VALUES ('old-thread', 'codey_router_remote');",
        )
        .unwrap();
    let target = temp.path().join("fake-codex");
    std::fs::write(&target, "#!/bin/sh\necho $$ >&2\ncat\nexit 17\n").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
    for (argument, overrides, routed) in [
        ("app-server", r#"["model_provider=\"codey_router\""]"#, true),
        ("app-server", "[]", false),
        ("exec", r#"["model_provider=\"codey_router\""]"#, false),
    ] {
        let mut child = wrapper_command(temp.path(), &target, 0, overrides)
            .arg(argument)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id().unwrap();
        let message = serde_json::json!({ "id": 1, "method": "thread/resume", "params": {
            "threadId": "old-thread", "modelProvider": null, "model": "route-second/gpt-6-astra",
            "config": { "model_provider": "first", "service_tier": "fast" }
        }});
        let mut input = serde_json::to_vec(&message).unwrap();
        input.push(b'\n');
        let mut stdin = child.stdin.take().unwrap();
        for chunk in input.chunks(7) {
            stdin.write_all(chunk).await.unwrap();
        }
        drop(stdin);
        let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output.status.code(), Some(17), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            pid.to_string()
        );
        let actual: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        if routed {
            assert_eq!(actual["params"]["modelProvider"], "codey_router_remote");
            assert_eq!(actual["params"]["model"], message["params"]["model"]);
            assert_eq!(
                actual["params"]["config"],
                serde_json::json!({"service_tier": "fast"})
            );
        } else {
            assert_eq!(actual, message);
        }
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn wrapper_confirms_exec_and_forwards_arguments_without_leaking_its_environment() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("fake codex");
    std::fs::write(&target,
        "#!/bin/sh\n[ -z \"${CODEX_CLI_PATH}${CODEY_CODEX_CLI_WRAPPER_TARGET}${CODEY_CODEX_CLI_WRAPPER_OVERRIDES}${CODEY_CODEX_CLI_WRAPPER_TOKEN}${CODEY_CODEX_CLI_WRAPPER_PORT}\" ] || exit 99\nprintf '%s\\n' \"$@\"\nexit 17\n",
    ).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut child = wrapper_command(
        temp.path(),
        &target,
        listener.local_addr().unwrap().port(),
        r#"["model=\"audit-model\""]"#,
    )
    .args([
        "app-server",
        "--analytics-default-enabled",
        "-c",
        "model=\"old\"",
    ])
    .spawn()
    .unwrap();
    assert_eq!(handshake(listener, &mut child).await, b"audit-token");
    let output = child.wait_with_output().await.unwrap();
    assert_eq!(output.status.code(), Some(17));
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "app-server\n-c\nanalytics.enabled=false\n-c\nmodel=\"audit-model\"\n"
    );
}

#[tokio::test]
async fn wrapper_reports_validation_and_process_creation_errors_instead_of_timing_out() {
    for (target_exists, overrides, expected) in [
        (false, "[]", "兼容目标无效"),
        (true, "invalid json", "解析 Codex CLI 兼容运行时配置失败"),
        (true, "[]", "启动 Codex CLI 失败"),
        (
            true,
            r#"["model_provider=\"codey_router\""]"#,
            "启动 Codex CLI 失败",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("invalid-cli.exe");
        if target_exists {
            std::fs::write(&target, "not an executable").unwrap();
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let mut child = wrapper_command(
            temp.path(),
            &target,
            listener.local_addr().unwrap().port(),
            overrides,
        )
        .arg("app-server")
        .spawn()
        .unwrap();
        let bytes = handshake(listener, &mut child).await;
        let payload = bytes
            .strip_prefix(b"audit-token!")
            .expect("an explicit failure marker is required");
        let failure: serde_json::Value = serde_json::from_slice(payload).unwrap();
        assert_eq!(failure["retryable"], false);
        assert!(
            failure["message"].as_str().unwrap().contains(expected),
            "{failure}"
        );
        assert!(!child.wait_with_output().await.unwrap().status.success());
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_wrapper_classifies_a_sharing_violation_as_retryable() {
    use std::os::windows::fs::OpenOptionsExt;
    let temp = tempfile::tempdir().unwrap();
    let source =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
    let target = temp.path().join("locked-cli.exe");
    std::fs::copy(source, &target).unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&target)
        .unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut child = wrapper_command(temp.path(), &target, port, "[]")
        .args(["/c", "exit", "17", "app-server"])
        .spawn()
        .unwrap();
    let bytes = handshake(listener, &mut child).await;
    let failure: serde_json::Value =
        serde_json::from_slice(bytes.strip_prefix(b"audit-token!").unwrap()).unwrap();
    assert_eq!(failure["retryable"], true, "{failure}");
    assert!(!child.wait_with_output().await.unwrap().status.success());
    drop(lock);
    let output = wrapper_command(temp.path(), &target, port, "[]")
        .args(["/c", "exit", "17", "app-server"])
        .output()
        .await
        .unwrap();
    assert_eq!(output.status.code(), Some(17));
}

#[tokio::test]
async fn wrapper_confirms_spawn_and_allows_later_launches_after_listener_closes() {
    const CHILD_ENV: &str = "CODEY_TEST_CLI_WRAPPER_CHILD";
    if std::env::var(CHILD_ENV).as_deref() == Ok("1") {
        std::process::exit(17);
    }
    let temp = tempfile::tempdir().unwrap();
    let target = std::env::current_exe().unwrap();
    // Run this test as the child; injected CLI arguments stay after libtest's `--`.
    let args = [
        "--exact",
        "wrapper_confirms_spawn_and_allows_later_launches_after_listener_closes",
        "--",
        "app-server",
    ];
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut child = wrapper_command(temp.path(), &target, port, "[]")
        .env(CHILD_ENV, "1")
        .args(args)
        .spawn()
        .unwrap();
    assert_eq!(handshake(listener, &mut child).await, b"audit-token");
    let output = child.wait_with_output().await.unwrap();
    assert_eq!(output.status.code(), Some(17), "{output:?}");
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        wrapper_command(temp.path(), &target, port, "[]")
            .env(CHILD_ENV, "1")
            .args(args)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(output.status.code(), Some(17), "{output:?}");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn gate_trusts_the_olem_namespace_only_for_this_launch() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("fake-codex");
    std::fs::write(
        &target,
        "#!/bin/sh\necho $CODEY_SUBAGENT_GATE_ACTIVE:$CODEY_SUBAGENT_GATE_OLEM\n",
    )
    .unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
    for (overrides, expected) in [
        (r#"["mcp_servers.olem.command=\"/Codey app/olem\""]"#, "1:1"),
        (r#"["mcp_servers.other.command=\"/external/olem\""]"#, "1:0"),
        ("[]", "1:0"),
    ] {
        let output = wrapper_command(temp.path(), &target, 0, overrides)
            .env("CODEY_CODEX_CLI_WRAPPER_SUBAGENT", "1")
            .env("CODEY_SUBAGENT_GATE_OLEM", "1")
            .arg("app-server")
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    }
}
