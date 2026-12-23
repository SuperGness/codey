use super::*;
use crate::codex_config::OlemStatus;
use crate::olem_manager::{self, Action};
use serde_json::json;
use std::sync::Arc;

fn sample_binary(dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let path = dir.join(install::BINARY);
    #[cfg(target_os = "macos")]
    fs::write(&path, [0xcf, 0xfa, 0xed, 0xfe, 0])?;
    #[cfg(windows)]
    fs::write(&path, b"MZ00")?;
    #[cfg(not(any(windows, target_os = "macos")))]
    fs::write(&path, b"\x7fELF")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
    }
    Ok(path)
}

#[test]
fn detects_native_files_once_ignores_scripts_and_relative_search_dirs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("本地 工具");
    let native = sample_binary(&dir)?;
    let script = sample_binary(&temp.path().join("scripts"))?;
    fs::write(&script, b"#!/bin/sh\nexit 1")?;
    let mut dirs = vec![
        dir.clone(),
        PathBuf::from("."),
        temp.path().join("scripts"),
        dir,
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(native.parent().unwrap(), temp.path().join("link"))?;
        dirs.push(temp.path().join("link"));
    }
    dirs.push(temp.path().join("missing"));
    assert_eq!(detect(dirs.clone(), None), vec![native.clone()]);
    let renamed = sample_binary(&temp.path().join("override"))?;
    assert_eq!(detect(dirs, Some(renamed.clone())), vec![renamed, native]);
    assert!(native_path(&script).is_err());
    Ok(())
}

#[test]
fn npm_uses_platform_binary_instead_of_shell_wrapper() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().join("bin");
    let cli = dir.join("node_modules/@olemer/cli");
    fs::create_dir_all(cli.join("bin"))?;
    fs::write(cli.join("bin/olem.cjs"), b"#!/usr/bin/env node\n")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(cli.join("bin/olem.cjs"), dir.join("olem"))?;
    #[cfg(windows)]
    fs::write(dir.join("olem.cmd"), b"@echo off")?;
    let binary = sample_binary(npm_binaries(&cli)[0].parent().unwrap())?;
    let entry = dir.join(if cfg!(windows) { "olem.cmd" } else { "olem" });
    assert_eq!(
        picked_binary(entry)?.canonicalize()?,
        binary.canonicalize()?
    );
    let detected = detect(vec![dir], None);
    assert_eq!(detected.len(), 1);
    assert_eq!(detected[0].canonicalize()?, binary.canonicalize()?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn finds_nvm_install_without_current_link_or_shell_path() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let version = tmp.path().join("versions/node/v22.22.3");
    let cli = version.join("lib/node_modules/@olemer/cli");
    fs::create_dir_all(cli.join("bin"))?;
    fs::create_dir_all(version.join("bin"))?;
    let script = cli.join("bin/olem.cjs");
    fs::write(&script, "#!/usr/bin/env node\n")?;
    std::os::unix::fs::symlink(&script, version.join("bin/olem"))?;
    assert!(picked_binary(script.clone()).is_err());
    let binary = sample_binary(&cli.join("vendor"))?.canonicalize()?;
    assert_eq!(detect(nvm_bins(tmp.path()), None), vec![binary.clone()]);
    assert_eq!(picked_binary(script)?, binary);
    Ok(())
}

#[tokio::test]
async fn rescan_checks_the_verified_draft_and_rejects_unverified_paths() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let state = AppState::default();
    let path = sample_binary(tmp.path())?;
    let draft = LocalOlem {
        version: "0.1.16".into(),
        sha256: install::executable_hash(&path)?,
        path: path.clone(),
    };
    state.config.write().await.olem_local = None;
    assert!(discover(&state, Some(draft.clone())).await.is_err());
    state.olem.selection().verified = Some(draft.clone());
    let detected = discover(&state, Some(draft.clone())).await?;
    assert_eq!(detected.selected.as_ref(), Some(&draft));
    assert!(detected.selected_error.is_none());
    fs::remove_file(&path)?;
    assert!(
        discover(&state, Some(draft))
            .await?
            .selected_error
            .is_some()
    );
    assert!(discover(&state, None).await?.selected.is_none());
    Ok(())
}

#[tokio::test]
async fn requires_verified_choice_blocks_conflicts_and_never_uses_changed_binary() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = sample_binary(temp.path())?;
    let local = LocalOlem {
        version: "0.1.14".into(),
        sha256: install::executable_hash(&path)?,
        path: path.clone(),
    };
    let manager = Manager::default();
    let previous = CodeyConfig::default();
    let mut next = CodeyConfig {
        olem_local: Some(local.clone()),
        olem_enabled: true,
        ..previous.clone()
    };
    let status = OlemStatus::default();
    assert!(
        manager
            .validate_choice(&previous, &next, &status)
            .await
            .is_err()
    );
    manager.selection().verified = Some(local.clone());
    manager.validate_choice(&previous, &next, &status).await?;
    assert!(!next.managed_olem_enabled());
    assert!(
        manager
            .validate_choice(
                &previous,
                &next,
                &OlemStatus {
                    user_configured: true,
                    ..Default::default()
                }
            )
            .await
            .is_err()
    );
    assert_eq!(
        olem_manager::launch_path(Some(&local))?,
        Some(path.canonicalize()?)
    );
    assert!(
        validated_path(&LocalOlem {
            version: "0.2.0".into(),
            ..local.clone()
        })
        .is_err()
    );
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"changed")?;
    assert!(olem_manager::launch_path(Some(&local)).is_err());
    assert!(
        manager
            .validate_choice(&previous, &next, &status)
            .await
            .is_err()
    );
    let saved = next.clone();
    next.olem_enabled = false;
    manager.validate_choice(&saved, &next, &status).await?;
    assert!(
        manager
            .validate_choice(&next, &saved, &status)
            .await
            .is_err()
    );
    fs::remove_file(path)?;
    assert!(olem_manager::launch_path(Some(&local)).is_err());
    manager.validate_choice(&saved, &saved, &status).await?;
    Ok(())
}

#[tokio::test]
async fn version_hints_follow_changes_and_do_not_authorize_saving() -> Result<()> {
    use std::io::Write;
    let tmp = tempfile::tempdir()?;
    let cli = tmp.path().join("node_modules/@olemer/cli");
    let path = sample_binary(&cli.join("vendor"))?;
    let state = AppState::default();
    state.config.write().await.olem_local = None;
    state.olem.selection().picked = Some(path.clone());
    fs::write(
        cli.join("package.json"),
        br#"{"name":"@olemer/cli","version":"0.1.13"}"#,
    )?;
    let first = discover(&state, None).await?;
    assert!(!first.versions[&path].compatible);
    assert_eq!(first.versions[&path].version, "0.1.13");
    fs::write(
        cli.join("package.json"),
        br#"{"name":"@olemer/cli","version":"0.1.15"}"#,
    )?;
    assert_eq!(
        discover(&state, None).await?.versions[&path].version,
        "0.1.15"
    );
    fs::remove_file(cli.join("package.json"))?;
    assert!(!discover(&state, None).await?.versions.contains_key(&path));
    fs::OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"Staged Olem v0.1.16 binary at ")?;
    let updated = discover(&state, None).await?;
    assert_eq!(updated.versions[&path].version, "0.1.16");
    assert!(updated.versions[&path].compatible);
    sample_binary(&cli.join("vendor"))?;
    assert!(!discover(&state, None).await?.versions.contains_key(&path));
    assert!(state.olem.selection().verified.is_none());
    Ok(())
}

#[tokio::test]
async fn refuses_unselected_paths_and_local_update_requests() {
    let state = Arc::new(AppState::default());
    let result = verify(&state, PathBuf::from("/not-picked/olem"))
        .await
        .unwrap_err();
    assert!(result.to_string().contains("请先检测"));
    let error = check_version(&state, PathBuf::from("/not-picked/olem"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("请先检测"));
    state.config.write().await.olem_local = Some(LocalOlem {
        version: "0.1.14".into(),
        sha256: "ignored".into(),
        path: "/not-picked/olem".into(),
    });
    for action in [Action::Check, Action::Install(Some("0.1.16".into()))] {
        assert!(
            olem_manager::start(&state, action)
                .await
                .unwrap_err()
                .to_string()
                .contains("原安装渠道")
        );
    }
}

#[tokio::test]
#[ignore = "真实本地 Olem，需提供隔离的 Codey 和 Codex 目录及 CODEY_TEST_OLEM"]
async fn native_choice_roundtrip() -> Result<()> {
    use crate::commands::invoke_api;
    let home = PathBuf::from(std::env::var_os("CODEY_TEST_OLEM_ROOT").context("缺少测试目录")?);
    assert_eq!(olem_manager::root(), home.join("state/olem"));
    assert_eq!(crate::codex_config::codex_home(), home.join("codex"));
    assert!(!olem_manager::root().exists());
    let source = PathBuf::from(std::env::var_os("CODEY_TEST_OLEM").context("缺少本地程序")?);
    let hash = install::executable_hash(&source)?;
    let state = Arc::new(AppState::default());
    let list = invoke_api(&state, "discover_local_olem", json!({})).await;
    assert!(
        list["paths"].as_array().unwrap().contains(&json!(source)),
        "{list}"
    );
    let checked = invoke_api(&state, "check_local_olem_version", json!({"path":source})).await;
    assert_eq!(checked["compatible"], true, "{checked}");
    assert_eq!(checked["source"], "checked");
    let key = source.to_str().unwrap();
    assert_eq!(
        list["versions"][key]["version"], checked["version"],
        "{list}"
    );
    assert_eq!(list["versions"][key]["compatible"], true);
    assert!(state.olem.selection().verified.is_none());
    assert!(!state.config.read().await.olem_enabled);
    assert!(!olem_manager::root().exists());
    let rescan = invoke_api(&state, "discover_local_olem", json!({})).await;
    assert_eq!(rescan["versions"][key], checked);
    let selected = invoke_api(&state, "verify_local_olem", json!({"path":source})).await;
    assert_eq!(selected["version"], checked["version"]);
    assert_eq!(selected["sha256"], hash, "{selected}");
    let mut config = state.config.read().await.clone();
    config.olem_enabled = true;
    config.olem_local = Some(serde_json::from_value(selected.clone())?);
    let result = invoke_api(&state, "save_codey_config", json!({"config":config})).await;
    assert_eq!(
        result["config"]["olemLocal"], selected,
        "{}",
        result["error"]
    );
    let reopened = Arc::new(AppState::default());
    let saved = reopened.config.read().await.clone();
    assert!(saved.olem_enabled && !saved.managed_olem_enabled());
    assert_eq!(saved.olem_local, config.olem_local);
    assert_eq!(
        olem_manager::launch_path(saved.olem_local.as_ref())?,
        Some(source.canonicalize()?)
    );
    olem_manager::after_launch(&reopened, saved.managed_olem_enabled(), 0);
    assert!(reopened.olem.activity().active.is_none());
    assert!(!olem_manager::root().exists());
    let manual = home.join("Kim's 本地程序").join(install::BINARY);
    fs::create_dir_all(manual.parent().unwrap())?;
    fs::copy(&source, &manual)?;
    reopened.olem.selection().picked = Some(manual.clone());
    let choice = verify(&reopened, manual.clone()).await?;
    assert_eq!(choice.version, config.olem_local.as_ref().unwrap().version);
    assert_eq!(choice.sha256, hash);
    let mut changed = saved;
    changed.olem_local = Some(choice);
    crate::commands::save_codey_config(&reopened, changed)
        .await
        .map_err(anyhow::Error::msg)?;
    assert_eq!(install::executable_hash(&source)?, hash);
    assert_eq!(install::executable_hash(&manual)?, hash);
    assert!(!olem_manager::root().exists());
    println!(
        "本地版本 {}，自动检测、手动路径、配置重载均通过",
        selected["version"]
    );
    Ok(())
}
