use super::*;
use crate::fs_util::sha256_hex;
use serde_json::json;
use std::{
    fs,
    io::{Cursor, Write},
};

#[test]
fn removes_managed_files_without_touching_user_paths() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("olem");
    install::prepare_root(&root)?;
    let version = root.join("v0.1.15-test");
    fs::create_dir_all(&version)?;
    fs::write(version.join("olem"), b"managed")?;
    fs::write(
        root.join("current.json"),
        br#"{"directory":"v0.1.15-test","sha256":"00"}"#,
    )?;
    fs::write(root.join("check.json"), b"cache")?;
    let user_path = tmp.path().join("user-olem");
    fs::write(&user_path, b"untouched")?;

    install::remove_managed(&root, &OlemStatus::default())?;

    assert!(!root.join("current.json").exists());
    assert!(!root.join("check.json").exists());
    assert!(!version.exists());
    assert!(root.join("install.lock").is_file());
    assert_eq!(fs::read(&user_path)?, b"untouched");
    Ok(())
}

#[test]
fn removal_preserves_installation_on_conflicting_unknown_or_running_config() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("olem");
    install::prepare_root(&root)?;
    let file = root.join("current.json");
    fs::write(&file, b"managed")?;
    for status in [
        OlemStatus {
            user_configured: true,
            ..Default::default()
        },
        OlemStatus {
            detection_failed: true,
            ..Default::default()
        },
        OlemStatus {
            component: ComponentStatus {
                running_version: Some("0.1.15".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    ] {
        assert!(install::remove_managed(&root, &status).is_err());
        assert_eq!(fs::read(&file)?, b"managed");
    }
    Ok(())
}

#[test]
fn rejects_escaped_paths_and_concurrent_installs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("olem");
    let guard = install::install_lock(&root)?;
    assert!(install::install_lock(&root).is_err());
    drop(guard);
    let _next = install::install_lock(&root)?;
    fs::write(
        root.join("current.json"),
        br#"{"directory":"../v0.1.15-test","sha256":"00"}"#,
    )?;
    assert!(current(&root).is_err());
    Ok(())
}

#[test]
fn windows_archive_only_writes_required_regular_files() -> Result<()> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for name in [
        "olem.exe",
        "LICENSE",
        "THIRD_PARTY_NOTICES.md",
        "../unexpected",
        "README.md",
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())?;
        zip.write_all(b"example")?;
    }
    let bytes = zip.finish()?.into_inner();
    let dir = tempfile::tempdir()?;
    let stage = tempfile::tempdir_in(dir.path())?;
    install::unpack(stage.path(), "windows.zip", &bytes)?;
    assert_eq!(fs::read_dir(stage.path())?.count(), 3);
    assert!(!dir.path().join("unexpected").exists());
    assert_eq!(fs::read(stage.path().join("olem.exe"))?, b"example");
    Ok(())
}

#[cfg(unix)]
fn fixture(version: &str, missing_tool: bool) -> Result<(release::Candidate, Vec<u8>)> {
    use flate2::{Compression, write::GzEncoder};
    let mut tools: Vec<_> = policy()
        .required_tools
        .iter()
        .map(|name| json!({"name":name,"inputSchema":{"type":"object"}}))
        .collect();
    if missing_tool {
        tools.pop();
    }
    let program = format!(
        r#"#!/bin/sh
read -r request
echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":"2025-11-25","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"olem","version":"{version}"}}}}}}'
read -r notice
read -r request
echo '{{"jsonrpc":"2.0","id":2,"result":{{"tools":{}}}}}'
"#,
        json!(tools)
    );
    let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, data) in [
        ("olem", program.as_str()),
        ("LICENSE", "license"),
        ("THIRD_PARTY_NOTICES.md", "notices"),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data.as_bytes())?;
    }
    let bytes = tar.into_inner()?.finish()?;
    Ok((
        release::Candidate {
            version: version.parse()?,
            size: Some(bytes.len() as u64),
            sha256: sha256_hex(&bytes),
            target: "aarch64-apple-darwin.tar.gz",
        },
        bytes,
    ))
}

#[cfg(unix)]
#[tokio::test]
async fn staged_upgrade_probes_before_switch_and_preserves_old_process_path() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().canonicalize()?.join("Olem 程序");
    install::prepare_root(&root)?;
    let (release, data) = fixture("0.1.14", false)?;
    install::activate(root.clone(), release, data).await?;
    let old = current(&root)?.unwrap();
    let (mut release, mut data) = fixture("0.1.15", false)?;
    data[2] ^= 1;
    assert!(
        install::activate(root.clone(), release.clone(), data)
            .await
            .is_err()
    );
    let (_, bytes) = fixture("0.1.15", false)?;
    release.version = "0.1.16".parse()?;
    assert!(
        install::activate(root.clone(), release, bytes)
            .await
            .is_err()
    );
    let (release, data) = fixture("0.1.15", true)?;
    let err = install::activate(root.clone(), release, data)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("olem_code_mode"));
    assert_eq!(current(&root)?.unwrap().path, old.path);
    let (release, data) = fixture("0.1.15", false)?;
    install::activate(root.clone(), release, data).await?;
    let mut status = OlemStatus::default();
    installed_status(&root, Some(&old.path), &mut status);
    assert!(old.path.is_file());
    assert_eq!(status.version.as_deref(), Some("0.1.15"));
    assert_eq!(status.component.running_version.as_deref(), Some("0.1.14"));
    let new = current(&root)?.unwrap();
    fs::write(new.path, b"changed")?;
    assert!(current(&root).is_err());
    Ok(())
}

#[test]
fn disabled_and_conflicting_configurations_do_not_start_downloads() {
    let state = Arc::new(AppState::default());
    after_launch(&state, false, 1);
    for status in [
        OlemStatus {
            user_configured: true,
            ..Default::default()
        },
        OlemStatus {
            detection_failed: true,
            ..Default::default()
        },
    ] {
        assert!(begin(&state, status, Action::Install(None), false).is_err());
    }
    assert!(begin(&state, OlemStatus::default(), Action::Check, false).is_err());
    assert!(
        begin(
            &state,
            OlemStatus::default(),
            Action::Install(Some("0.1.15".into())),
            false
        )
        .is_err()
    );
    assert!(state.olem.activity().active.is_none());
}

#[test]
fn unmanage_olem_excludes_manual_and_automatic_component_operations() -> Result<()> {
    let state = Arc::new(AppState::default());
    let guard = state.olem.begin_removal()?;
    assert!(state.olem.begin_removal().is_err());
    for automatic in [false, true] {
        let installed = OlemStatus {
            available: true,
            ..Default::default()
        };
        assert!(begin(&state, installed, Action::Check, automatic).is_err());
        assert!(
            begin(
                &state,
                OlemStatus::default(),
                Action::Install(None),
                automatic
            )
            .is_err()
        );
        assert!(state.olem.activity().active.is_none());
    }
    drop(guard);
    assert!(state.olem.begin_removal().is_ok());
    state.olem.activity().active = Some(OlemStatus::default());
    assert!(state.olem.begin_removal().is_err());
    Ok(())
}

#[tokio::test]
async fn unmanage_olem_requires_restart_until_next_launch() -> Result<()> {
    use crate::commands::{invoke_api, runtime_status, save_codey_config};
    use crate::launcher::CodeyRuntime;

    // codex_home 在进程内只初始化一次，子进程隔离配置、租约和组件目录。
    const CHILD: &str = "CODEY_UNMANAGE_TEST_HOME";
    let Some(home) = std::env::var_os(CHILD) else {
        let temp = tempfile::tempdir()?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "olem_manager::tests::unmanage_olem_requires_restart_until_next_launch",
            ])
            .env(CHILD, temp.path())
            .env("HOME", temp.path())
            .env("USERPROFILE", temp.path())
            .env_remove("APPDATA")
            .env_remove("XDG_CONFIG_HOME")
            .env("CODEX_HOME", temp.path().join("codex"))
            .env("CODEY_APP_STATE_DIR", temp.path().join("state"))
            .output()?;
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(temp.path().join("codex/config.toml.bak").is_file());
        return Ok(());
    };
    let home = PathBuf::from(home);
    assert_eq!(codex_home(), home.join("codex"));
    assert_eq!(root(), home.join("state/olem"));
    assert!(crate::config::default_config_path().starts_with(&home));
    fs::create_dir_all(codex_home())?;
    let path = codex_home().join("config.toml");
    let external = "[mcp_servers.external]\ncommand = 'olem'\n";
    fs::write(&path, external)?;
    let state = Arc::new(AppState::default());
    let config = crate::config::CodeyConfig {
        olem_enabled: false,
        local_router_enabled: false,
        ..Default::default()
    };
    *state.config.write().await = config.clone();
    let stopped = invoke_api(&state, "unmanage_olem", json!({})).await;
    assert_eq!(stopped["restartRequired"], false, "{stopped}");
    assert!(!state.olem.requires_restart(false));

    *state.runtime.lock().await = Some(Arc::new(CodeyRuntime::for_model_delivery_test(
        config.clone(),
        "",
        None,
    )));
    let refresh = || async { runtime_status(&state).await.unwrap()["restartRequired"].clone() };
    assert_eq!(refresh().await, false);
    let missing = invoke_api(&state, "unmanage_olem", json!({})).await;
    assert_eq!(missing["status"], "failed");
    assert_eq!(refresh().await, false);
    fs::write(&path, external)?;
    let result = invoke_api(&state, "unmanage_olem", json!({})).await;
    assert_eq!(result["restartRequired"], true, "{result}");
    assert_eq!(result["status"]["externalOlem"], false);
    assert_eq!(refresh().await, true);
    let saved = save_codey_config(&state, config)
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(saved["restartRequired"], true);
    assert_eq!(refresh().await, true);
    after_launch(&state, false, 1);
    assert_eq!(refresh().await, false);
    Ok(())
}

fn check_test_home() -> Result<()> {
    let dir = PathBuf::from(std::env::var_os("CODEY_TEST_OLEM_ROOT").context("缺少测试目录")?);
    assert_eq!(root(), dir.join("state/olem"));
    assert_eq!(codex_home(), dir.join("codex"));
    Ok(())
}

async fn operation(
    state: &Arc<AppState>,
    command: &str,
    args: serde_json::Value,
) -> Result<serde_json::Value> {
    use crate::commands::invoke_api;
    let pending = if command == "install_olem" {
        "installing"
    } else {
        "checking"
    };
    let initial = invoke_api(state, command, args).await;
    assert_eq!(initial[pending], true, "{initial}");
    let result = tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            let status = invoke_api(state, "get_olem_status", json!({})).await;
            if status[pending] != true {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    println!("{command} {result}");
    Ok(result)
}

#[tokio::test]
#[ignore = "在隔离目录预装旧版 Olem，提供 CODEY_TEST_OLEM 后实测来源切换和升级"]
async fn upgrade_after_local_reuse() -> Result<()> {
    use crate::commands::{invoke_api, save_codey_config};
    check_test_home()?;
    let old = current(&root())?.context("需要已安装的旧版 Olem")?;
    let source = PathBuf::from(std::env::var_os("CODEY_TEST_OLEM").context("缺少本地程序")?);
    let hash = install::executable_hash(&source)?;
    let state = Arc::new(AppState::default());
    let list = invoke_api(&state, "discover_local_olem", json!({})).await;
    assert!(list["paths"].as_array().unwrap().contains(&json!(source)));
    let selected = local::verify(&state, source.clone()).await?;
    let mut config = state.config.read().await.clone();
    config.olem_enabled = true;
    config.olem_local = Some(selected.clone());
    save_codey_config(&state, config)
        .await
        .map_err(anyhow::Error::msg)?;
    assert!(start(&state, Action::Check).await.is_err());
    assert_eq!(current(&root())?.unwrap().path, old.path);
    let mut managed = state.config.read().await.clone();
    managed.olem_local = None;
    save_codey_config(&state, managed)
        .await
        .map_err(anyhow::Error::msg)?;
    let check = operation(&state, "check_olem_update", json!({})).await?;
    assert_eq!(check["version"], old.version);
    let latest = check["latestVersion"].as_str().context("未发现更新")?;
    let updated = operation(&state, "install_olem", json!({"version": latest})).await?;
    assert_eq!(updated["version"], latest);
    assert!(updated["installError"].is_null());
    assert!(state.olem.pending_restart());
    assert_ne!(launch_path(None)?.unwrap(), old.path);
    assert!(old.path.is_file());
    assert_eq!(launch_path(Some(&selected))?, Some(source.canonicalize()?));
    assert_eq!(install::executable_hash(&source)?, hash);
    Ok(())
}

#[tokio::test]
#[ignore = "真实 GitHub 下载，需使用独立的 CODEY_APP_STATE_DIR 与 CODEX_HOME"]
async fn github_install_and_check() -> Result<()> {
    check_test_home()?;
    assert!(!root().exists());
    let state = Arc::new(AppState::default());
    for command in ["install_olem", "check_olem_update"] {
        let result = operation(&state, command, json!({})).await?;
        assert!(
            result["installError"].is_null()
                && result["available"] == true
                && result["latestVersion"].is_null()
        );
    }
    let path = current(&root())?.unwrap().path;
    // 过期提示不能直接用于安装。重新检查必须清掉旧提示并保留当前可用程序。
    let mut stale = last_check(&root()).unwrap();
    let mut version = Version::parse(&stale.version)?;
    version.patch += 1;
    stale.version = version.to_string();
    atomic_write_private(&root().join("check.json"), &serde_json::to_vec(&stale)?)?;
    let refused = operation(&state, "install_olem", json!({"version":stale.version})).await?;
    assert!(
        refused["installError"]
            .as_str()
            .unwrap()
            .contains("发布信息已变化")
    );
    let refreshed = operation(&state, "check_olem_update", json!({})).await?;
    assert!(refreshed["installError"].is_null() && refreshed["latestVersion"].is_null());
    assert_eq!(current(&root())?.unwrap().path, path);
    println!("installed {}", path.display());
    for name in ["LICENSE", "THIRD_PARTY_NOTICES.md"] {
        assert!(path.with_file_name(name).is_file());
    }
    Ok(())
}

#[tokio::test]
#[ignore = "使用全新隔离目录，实际下载并检查以前已启用的 Olem"]
async fn migrate_enabled_install_and_refresh_expired_check() -> Result<()> {
    check_test_home()?;
    assert!(!root().exists());
    let state = Arc::new(AppState::default());
    state.config.write().await.olem_enabled = true;
    after_launch(&state, true, 0);
    tokio::time::timeout(Duration::from_secs(180), async {
        while !state.olem.pending_restart() {
            assert_eq!(state.olem.activity().error, None);
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    let installed = current(&root())?.context("未完成补装")?;
    let mut previous = last_check(&root()).context("缺少首次检查记录")?;
    previous.at -= CHECK_INTERVAL;
    atomic_write_private(&root().join("check.json"), &serde_json::to_vec(&previous)?)?;
    let next = state.runtime_generation.fetch_add(1, Ordering::AcqRel) + 1;
    after_launch(&state, true, next);
    tokio::time::timeout(Duration::from_secs(30), async {
        while last_check(&root()).is_none_or(|c| c.at <= previous.at) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    assert_eq!(current(&root())?.unwrap().path, installed.path);
    assert!(!state.olem.pending_restart());
    Ok(())
}

#[tokio::test]
#[ignore = "使用隔离目录里已安装的 Olem 和不可连接的测试代理"]
async fn offline_check_keeps_installed_olem_usable() -> Result<()> {
    check_test_home()?;
    assert_eq!(std::env::var("HTTPS_PROXY")?, "http://127.0.0.1:1");
    let old = current(&root())?.context("需要已安装的 Olem")?;
    let state = Arc::new(AppState::default());
    state.config.write().await.olem_enabled = true;
    let initial = start(&state, Action::Check).await?;
    assert!(initial.available && initial.component.checking);
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let result = status(&state).await?;
            if !result.component.checking {
                break Ok::<_, anyhow::Error>(result);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    let error = result
        .component
        .install_error
        .context("断网时应提示检查失败")?;
    assert!(error.contains("连接 GitHub 发布服务失败"), "{error}");
    assert!(result.available && !state.olem.pending_restart());
    assert_eq!(current(&root())?.unwrap().path, old.path);
    crate::codex_extensions::verify_managed_stdio(
        &json!({"command": old.path,"args": MCP_ARGS}),
        old.path.parent().unwrap().to_owned(),
        &old.version,
        &policy().required_tools,
    )
    .await
}

#[tokio::test]
#[ignore = "下载并校验 Windows x64 官方压缩包，不运行 Windows 程序"]
async fn github_windows_archive() -> Result<()> {
    let client = release::client().await?;
    let tag = release::latest_tag(&client).await?;
    let candidate = release::resolve(&client, "x86_64-pc-windows-msvc.zip", tag).await?;
    let data = release::download(&client, &candidate, |_, _| {}).await?;
    assert_eq!(sha256_hex(&data), candidate.sha256);
    let tmp = tempfile::tempdir()?;
    install::unpack(tmp.path(), candidate.target, &data)?;
    assert_eq!(&fs::read(tmp.path().join("olem.exe"))?[..2], b"MZ");
    println!(
        "Windows x64 Olem {} verified: {} bytes",
        candidate.version,
        data.len()
    );
    Ok(())
}
