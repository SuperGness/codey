use super::*;
use serde_json::{Value as Json, json};

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
    marker: PathBuf,
    binary: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let home = base.join("Codex 目录");
        fs::create_dir_all(&home).unwrap();
        Self {
            _temp: temp,
            home,
            marker: base.join("state/codex-lease.json"),
            binary: base
                .join("Kim's 工具")
                .join(if cfg!(windows) { "olem.exe" } else { "olem" }),
        }
    }

    fn apply(
        &self,
        router: bool,
        enabled: bool,
        policies: bool,
    ) -> Result<AppliedRuntimeRouterConfig> {
        apply_isolated_runtime_router_config(
            &self.home,
            RouterApplyOptions {
                local_router: router.then(test_runtime_router_endpoint),
                remote_compaction_models: None,
                stream_max_retries: 5,
                use_official_catalog: false,
                model_contexts: None,
                required_catalog_models: &Default::default(),
                default_model: None,
                olem_command: enabled.then_some(self.binary.as_path()),
                subagent_optimization: policies,
                subagent_model: DEFAULT_SUBAGENT_MODEL,
                subagent_reasoning_effort: DEFAULT_SUBAGENT_REASONING_EFFORT,
                subagent_roles: None,
                scope_guard: policies,
                marker: &self.marker,
                backup_root: &self.marker.with_file_name("backups"),
            },
        )
    }

    fn status(&self) -> Result<OlemStatus> {
        olem::status_at(
            &self.home,
            &self.marker.with_file_name("olem"),
            &self.marker,
        )
    }

    fn restore(&self) {
        assert!(restore_runtime_config_at(&self.home, &self.marker, false).unwrap());
        assert!(!self.marker.exists());
    }
}

#[test]
fn unmanage_removes_external_servers_hooks_and_trusted_project_entries() -> Result<()> {
    let fixture = Fixture::new();
    let project = fixture.home.with_file_name("项目");
    let untrusted = fixture.home.with_file_name("未信任项目");
    fs::create_dir_all(project.join(".codex"))?;
    fs::create_dir_all(untrusted.join(".codex"))?;
    fs::write(
        fixture.home.join("config.toml"),
        format!(
            "[mcp_servers.external]\ncommand = \"olem\"\nargs = [\"mcp\", \"--global\", \"--host\", \"codex\", \"--mode\", \"full\"]\n\n[features.code_mode]\ndirect_only_tool_namespaces = [\"mcp__olem\", \"mcp__other\"]\n\n[projects.'{}']\ntrust_level = \"trusted\"\n\n[projects.'{}']\ntrust_level = \"untrusted\"\n",
            project.display(),
            untrusted.display()
        ),
    )?;
    fs::write(
        fixture.home.join("hooks.json"),
        r#"{
  "description": "keep this file",
  "hooks": {
    "SessionStart": [{
      "hooks": [
        {"type": "command", "command": "olem hook session-start --host codex", "timeout": 5},
        {"type": "command", "command": "echo keep", "timeout": 5}
      ]
    }]
  }
}
"#,
    )?;
    fs::write(
        project.join(".codex/config.toml"),
        "[mcp_servers.olem]\ncommand = \"olem\"\nargs = [\"mcp\", \"--global\", \"--host\", \"codex\", \"--mode\", \"full\"]\n",
    )?;
    fs::write(
        untrusted.join(".codex/config.toml"),
        "[mcp_servers.olem]\ncommand = \"olem\"\nargs = [\"mcp\", \"--global\", \"--host\", \"codex\", \"--mode\", \"full\"]\n",
    )?;

    let before = olem::status_at(
        &fixture.home,
        &fixture.marker.with_file_name("olem"),
        &fixture.marker,
    )?;
    assert!(before.user_configured && before.external_olem);

    let report = unmanage_olem_at(&fixture.home, &fixture.marker)?;
    assert_eq!(report.config_files.len(), 2);
    assert_eq!(report.hooks_files.len(), 1);
    let config = fs::read_to_string(fixture.home.join("config.toml"))?;
    assert!(!config.contains("command = \"olem\""));
    assert!(config.contains("mcp__other"));
    let project_config = fs::read_to_string(project.join(".codex/config.toml"))?;
    assert!(!project_config.contains("command = \"olem\""));
    let untrusted_config = fs::read_to_string(untrusted.join(".codex/config.toml"))?;
    assert!(untrusted_config.contains("command = \"olem\""));
    let hooks = fs::read_to_string(fixture.home.join("hooks.json"))?;
    assert!(!hooks.contains("olem hook"));
    assert!(hooks.contains("echo keep"));

    let after = olem::status_at(
        &fixture.home,
        &fixture.marker.with_file_name("olem"),
        &fixture.marker,
    )?;
    assert!(!after.user_configured && !after.external_olem);
    Ok(())
}

#[test]
fn unmanage_preserves_running_codey_olem_hooks() -> Result<()> {
    let fixture = Fixture::new();
    let running = fixture.marker.with_file_name("running").join("olem");
    let project = fixture.home.with_file_name("项目钩子");
    fs::create_dir_all(running.parent().unwrap())?;
    fs::create_dir_all(fixture.marker.parent().unwrap())?;
    fs::create_dir_all(project.join(".codex"))?;
    let commands = olem::hook_commands(&running);
    let session_start = &commands[0].1;
    let managed_handler = json!({
        "type": "command",
        "command": session_start.command,
        "commandWindows": session_start.command_windows,
        "timeout": 5,
    });
    fs::write(
        fixture.home.join("config.toml"),
        format!(
            "[mcp_servers.external]\ncommand = \"olem\"\nargs = [\"mcp\", \"--global\", \"--host\", \"codex\", \"--mode\", \"full\"]\n\n[projects.'{}']\ntrust_level = \"trusted\"\n\n[[hooks.SessionStart]]\nhooks = []\n\n[[hooks.SessionStart]]\nhooks = [{{ type = \"command\", command = {}, timeout = 5 }}]\n",
            project.display(),
            toml_edit::value(&session_start.command),
        ),
    )?;
    fs::write(
        fixture.home.join("hooks.json"),
        serde_json::to_vec_pretty(&json!({
            "hooks": {
                "SessionStart": [
                    {
                        "hooks": [
                            managed_handler,
                            // 第二条相同托管钩子属于用户重复配置，应被移除。
                            managed_handler,
                            {
                                "type": "command",
                                "command": "olem hook session-start --host codex",
                                "timeout": 5
                            }
                        ]
                    },
                    {
                        // 带 matcher 的同路径钩子不属于 Codey 托管项，应被移除。
                        "matcher": "startup",
                        "hooks": [managed_handler]
                    },
                    {
                        // 原本就为空的无关分组必须保留。
                        "hooks": []
                    }
                ]
            }
        }))?,
    )?;
    fs::write(
        project.join(".codex/hooks.json"),
        serde_json::to_vec_pretty(&json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [managed_handler]
                }]
            }
        }))?,
    )?;
    fs::write(
        &fixture.marker,
        serde_json::to_vec(&json!({
            "backupDir": fixture.marker.with_file_name("backup"),
            "subagentModel": "model",
            "subagentReasoningEffort": "medium",
            "runtimeHome": fixture.home,
            "runtimeHooksApplied": true,
            "olemCommand": running,
        }))?,
    )?;

    let report = unmanage_olem_at(&fixture.home, &fixture.marker)?;
    assert!(report.changed());
    let config = fs::read_to_string(fixture.home.join("config.toml"))?;
    assert!(!config.contains("command = \"olem\""));
    let doc = config.parse::<toml_edit::DocumentMut>()?;
    let groups = doc["hooks"]["SessionStart"].as_array_of_tables().unwrap();
    assert_eq!(groups.len(), 1, "{config}");
    assert!(
        groups.get(0).unwrap()["hooks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        config.contains("hooks = []"),
        "应保留 config.toml 原有的空分组：{config}"
    );

    let hooks: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.home.join("hooks.json"))?)?;
    let groups = hooks["hooks"]["SessionStart"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{hooks}");
    assert_eq!(groups[0]["hooks"].as_array().unwrap().len(), 1);
    assert_eq!(groups[0]["hooks"][0], managed_handler);
    assert_eq!(groups[1]["hooks"].as_array().unwrap().len(), 0);

    let project_hooks: serde_json::Value =
        serde_json::from_slice(&fs::read(project.join(".codex/hooks.json"))?)?;
    assert!(project_hooks.get("hooks").is_none(), "{project_hooks}");

    let after = olem::status_at(
        &fixture.home,
        &fixture.marker.with_file_name("olem"),
        &fixture.marker,
    )?;
    assert!(!after.user_configured && !after.external_olem);
    Ok(())
}

#[test]
fn unmanage_uses_one_global_snapshot_and_rolls_back_through_config_manager() -> Result<()> {
    let fixture = Fixture::new();
    let manager = ConfigManager::for_home(&fixture.home);
    let path = manager.path();
    fs::write(path, "[mcp_servers.external]\ncommand = 'olem'\n")?;
    let stale = manager.reload()?;
    let original =
        "\u{feff}# 用户修改\r\nmodel = 'latest'\r\n[mcp_servers.external]\r\ncommand = 'olem'";
    fs::write(path, original)?;

    let mut backups = Vec::new();
    assert!(olem::remove_global_olem_config(&stale, &mut backups).is_err());
    assert!(backups.is_empty());
    assert_eq!(fs::read_to_string(path)?, original);

    let current = manager.reload()?;
    assert!(olem::remove_global_olem_config(&current, &mut backups)?);
    let written = fs::read(path)?;
    assert_ne!(written, current.raw());
    assert!(olem::restore_unmanage_backups(backups).is_empty());
    assert_eq!(fs::read_to_string(path)?, original);
    assert_eq!(fs::read(path.with_file_name("config.toml.bak"))?, written);
    assert_eq!(manager.reload()?.revision(), current.revision());
    Ok(())
}

#[test]
fn unmanage_rollback_preserves_later_edits_and_deletions() -> Result<()> {
    let fixture = Fixture::new();
    let global = fixture.home.join("config.toml");
    let project = fixture.home.with_file_name("project.toml");
    let hooks = fixture.home.join("hooks.json");
    let unchanged = fixture.home.with_file_name("other-project.toml");
    let original = "[mcp_servers.external]\ncommand = 'olem'\n";
    for path in [&global, &project, &unchanged] {
        fs::write(path, original)?;
    }
    fs::write(
        &hooks,
        r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"olem hook session-start"}]}]}}"#,
    )?;
    let mut backups = Vec::new();
    let snapshot = ConfigManager::new(&global).reload()?;
    assert!(olem::remove_global_olem_config(&snapshot, &mut backups)?);
    assert!(olem::remove_project_olem_config(&unchanged, &mut backups)?);
    assert!(olem::remove_project_olem_config(&project, &mut backups)?);
    assert!(olem::remove_olem_hooks_file(&hooks, None, &mut backups)?);
    fs::write(&global, "model = 'user'\n")?;
    fs::write(&project, "model = 'project'\n")?;
    fs::remove_file(&hooks)?;

    let failed = olem::restore_unmanage_backups(backups);
    assert_eq!(failed.len(), 3);
    for path in [&global, &project, &hooks] {
        assert!(
            failed
                .iter()
                .any(|message| message.starts_with(&path.display().to_string()))
        );
    }
    assert_eq!(fs::read_to_string(&global)?, "model = 'user'\n");
    assert_eq!(fs::read_to_string(&project)?, "model = 'project'\n");
    assert!(!hooks.exists());
    assert_eq!(fs::read_to_string(&unchanged)?, original);
    Ok(())
}

#[test]
fn unmanage_preserves_unrelated_same_name_server() -> Result<()> {
    let fixture = Fixture::new();
    fs::write(
        fixture.home.join("config.toml"),
        "[mcp_servers.olem]\ncommand = \"other-tool\"\n",
    )?;
    let report = unmanage_olem_at(&fixture.home, &fixture.marker)?;
    assert!(!report.changed());
    assert_eq!(
        fs::read_to_string(fixture.home.join("config.toml"))?,
        "[mcp_servers.olem]\ncommand = \"other-tool\"\n"
    );
    Ok(())
}

fn override_value(applied: &AppliedRuntimeRouterConfig, key: &str) -> Value {
    let mut entries = applied
        .runtime_config_overrides
        .iter()
        .filter_map(|s| s.strip_prefix(&format!("{key}=")));
    let value = entries.next().unwrap_or_else(|| panic!("missing {key}"));
    assert!(entries.next().is_none(), "duplicate {key}");
    value.parse().unwrap()
}

fn assert_inactive(applied: &AppliedRuntimeRouterConfig) {
    assert!(!applied.olem_active);
    for entry in &applied.runtime_config_overrides {
        assert!(!entry.starts_with("mcp_servers.olem."), "{entry}");
        assert!(!entry.contains(CODEY_OLEM_GUIDANCE));
    }
}

#[test]
fn olem_registration_is_temporary_on_both_launch_paths() {
    for router in [false, true] {
        let f = Fixture::new();
        let config = r#"developer_instructions = "User policy"
tool_output_token_limit = 16000
mcp_servers = { other = { command = "solemn", args = ["repo/olemore"] } }
features = { code_mode = { direct_only_tool_namespaces = ["mcp__other"] } }
"#;
        fs::write(f.home.join("config.toml"), config).unwrap();
        for enabled in [false, true, false] {
            let applied = f.apply(router, enabled, false).unwrap();
            assert_eq!(applied.olem_startup_error, None);
            assert_eq!(
                fs::read_to_string(f.home.join("config.toml")).unwrap(),
                config
            );
            assert_eq!(f.home.join("hooks.json").exists(), enabled);
            if enabled {
                assert!(applied.olem_active);
                assert_eq!(
                    override_value(&applied, "mcp_servers.olem.command").as_str(),
                    f.binary.to_str()
                );
                let args = override_value(&applied, "mcp_servers.olem.args");
                assert_eq!(
                    args.as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap())
                        .collect::<Vec<_>>(),
                    ["mcp", "--global", "--host", "codex", "--mode", "full"]
                );
                let namespaces =
                    override_value(&applied, "features.code_mode.direct_only_tool_namespaces");
                assert_eq!(
                    namespaces
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap())
                        .collect::<Vec<_>>(),
                    ["mcp__other", "mcp__olem"]
                );
                assert_eq!(
                    override_value(&applied, "developer_instructions")
                        .as_str()
                        .unwrap(),
                    format!("User policy\n\n{CODEY_OLEM_GUIDANCE}")
                );
                assert!(
                    applied
                        .runtime_config_overrides
                        .iter()
                        .all(|v| !v.starts_with("tool_output_token_limit="))
                );
            } else {
                assert_inactive(&applied);
                assert!(
                    !applied
                        .runtime_config_overrides
                        .iter()
                        .any(|entry| entry.starts_with("hooks.state=")
                            || entry.starts_with("features.hooks="))
                );
            }
            f.restore();
            assert!(!f.home.join("hooks.json").exists());
            assert!(!f.home.join("AGENTS.md").exists());
            assert!(!f.home.join("skills").exists());
        }
    }
}

#[test]
fn switching_olem_sources_preserves_calls_and_savings() -> Result<()> {
    use rusqlite::Connection;
    let mut f = Fixture::new();
    let project = f.home.with_file_name("项目");
    let data = project.join(".git/olem");
    fs::create_dir_all(&data)?;
    fs::write(
        f.home.join("config.toml"),
        format!(
            "[projects.'{}']\ntrust_level='trusted'\n",
            project.display()
        ),
    )?;
    let history = Connection::open(f.home.join(crate::sqlite_util::THREAD_HISTORY_DB))?;
    history.execute_batch(
        "CREATE TABLE thread_items(thread_id TEXT, item_type TEXT, item_id TEXT, item_json TEXT);",
    )?;
    let events = Connection::open(data.join("olem.db"))?;
    events.execute_batch(
        "CREATE TABLE telemetry_events(saved_read_bytes INTEGER, raw_bytes INTEGER, folded_bytes INTEGER);",
    )?;
    let managed = f
        .marker
        .with_file_name("olem/v0.1.14-abc")
        .join(f.binary.file_name().unwrap());
    let local = f.binary.clone();
    for (index, binary) in [managed.clone(), local, managed].into_iter().enumerate() {
        f.binary = binary;
        let applied = f.apply(index == 1, true, false)?;
        assert_eq!(
            override_value(&applied, "mcp_servers.olem.command").as_str(),
            f.binary.to_str()
        );
        assert!(!f.status()?.user_configured);
        let call = json!({"server":"olem", "tool":"olem_explore", "status":"completed", "arguments":{"cwd":project}});
        history.execute(
            "INSERT INTO thread_items VALUES ('thread', 'mcpToolCall', ?1, ?2)",
            [index.to_string(), call.to_string()],
        )?;
        events.execute_batch("INSERT INTO telemetry_events VALUES (10, 100, 40);")?;
        let count = index + 1;
        let gain = serde_json::to_value(query_olem_gain(&f.home)?)?;
        assert_eq!(gain["toolCalls"]["explore"], count);
        assert_eq!(gain["eventCount"], count);
        assert_eq!(gain["duplicateReadSavedBytes"], 10 * count);
        assert_eq!(gain["logSavedBytes"], 60 * count);
        f.restore();
        assert_eq!(serde_json::to_value(query_olem_gain(&f.home)?)?, gain);
    }
    Ok(())
}

#[test]
fn existing_olem_or_a_reserved_server_name_blocks_all_embedded_registration() {
    for (config, id) in [
        (
            r#"[mcp_servers.olem]
url = "https://example.test/mcp"
enabled = false"#,
            "olem",
        ),
        (
            r#"mcp_servers = { repo = { command = 'C:\Users\测试 目录\OLEM.exe', args = ['mcp'] } }"#,
            "repo",
        ),
        (
            r#"[mcp_servers.alpha]
command = "npx"
args = ["--yes", "@olemer/cli@1.2.3", "mcp"]"#,
            "alpha",
        ),
        (
            r#"[mcp_servers.beta]
command = "node"
args = ["/opt/olem.cjs", "mcp"]"#,
            "beta",
        ),
    ] {
        let f = Fixture::new();
        fs::write(f.home.join("config.toml"), config).unwrap();
        let status = f.status().unwrap();
        assert_eq!(status.server_id.as_deref(), Some(id));
        assert!(status.user_configured);
        let applied = f.apply(false, true, false).unwrap();
        assert_inactive(&applied);
        assert!(applied.olem_startup_error.as_deref().unwrap().contains(id));
        assert!(!f.home.join("hooks.json").exists());
        f.restore();
        assert_eq!(
            fs::read_to_string(f.home.join("config.toml")).unwrap(),
            config
        );
    }
}

#[test]
fn existing_olem_hooks_in_either_source_prevent_duplicates() {
    for (config, hooks) in [
        (
            r#"[[hooks.SessionStart]]
[[hooks.SessionStart.hooks]]
type = "command"
command = "'/my tools/olem' hook session-start --host codex"
"#,
            json!({}),
        ),
        (
            r#"hooks = { PreCompact = [{hooks = [{type = "command", command = "olem hook pre-compact --host codex"}]}] }"#,
            json!({}),
        ),
        (
            "",
            json!({"hooks":{"PreCompact":[{"hooks":[{"type":"command","command":"other","commandWindows":"& 'C:\\User Files\\olem.exe' hook pre-compact --host codex"}]}]}}),
        ),
    ] {
        let f = Fixture::new();
        fs::write(f.home.join("config.toml"), config).unwrap();
        fs::write(f.home.join("hooks.json"), hooks.to_string()).unwrap();
        assert!(f.status().unwrap().user_configured);
        let applied = f.apply(false, true, true).unwrap();
        assert_inactive(&applied);
        assert!(applied.olem_startup_error.unwrap().contains("会话钩子"));
        f.restore();
        assert_eq!(
            fs::read_to_string(f.home.join("hooks.json")).unwrap(),
            hooks.to_string()
        );
        assert_eq!(
            fs::read_to_string(f.home.join("config.toml")).unwrap(),
            config
        );
    }
}

#[test]
fn olem_hooks_are_trusted_at_their_actual_positions_and_preserve_concurrent_edits() {
    let f = Fixture::new();
    let path = f.home.join("hooks.json");
    let user = json!({"type":"command","command":"echo mine"});
    let original = json!({"description":"my own","hooks":{
        "SessionStart":[{"hooks":[user]}],
        "PreCompact":[{"hooks":[user]}, {"hooks":[user]}]
    }});
    fs::write(&path, original.to_string()).unwrap();
    let applied = f.apply(false, true, true).unwrap();
    let mut doc: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let states = override_value(&applied, "hooks.state");
    let states = states.as_inline_table().unwrap();
    assert_eq!(
        states.len(),
        SUBAGENT_GATE_HOOKS.len() + SCOPE_GUARD_HOOKS.len() + 2
    );
    for (event, key, index, verb) in [
        ("SessionStart", "session_start", 1, "session-start"),
        ("PreCompact", "pre_compact", 2, "pre-compact"),
    ] {
        let group = &mut doc["hooks"][event][index];
        assert!(group.get("matcher").is_none());
        let handler = &group["hooks"][0];
        let command = handler[if cfg!(windows) {
            "commandWindows"
        } else {
            "command"
        }]
        .as_str()
        .unwrap();
        assert!(command.ends_with(&format!(" hook {verb} --host codex")));
        assert!(
            handler["commandWindows"]
                .as_str()
                .unwrap()
                .contains("Kim''s 工具")
        );
        let hash = crate::subagent_gate::hook_trust_hash(key, None, command, 5);
        let state_key = format!("{}:{key}:{index}:0", path.display());
        assert_eq!(
            states[&state_key].as_inline_table().unwrap()["trusted_hash"].as_str(),
            Some(hash.as_str())
        );
        group["hooks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"command","command":"echo concurrent"}));
    }
    assert_eq!(doc["hooks"]["SessionStart"].as_array().unwrap().len(), 3);
    assert_eq!(doc["hooks"]["PreCompact"].as_array().unwrap().len(), 3);
    doc["description"] = json!("edited");
    doc["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(json!({"hooks":[user]}));
    fs::write(&path, doc.to_string()).unwrap();
    f.restore();
    let restored: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let new_group = json!({"hooks":[{"type":"command","command":"echo concurrent"}]});
    assert_eq!(
        restored,
        json!({"description":"edited","hooks":{
            "SessionStart":[{"hooks":[user]}, new_group],
            "PreCompact":[{"hooks":[user]}, {"hooks":[user]}, new_group],
            "Stop":[{"hooks":[user]}]
        }})
    );
}

#[test]
fn concurrent_hook_updates_retain_modified_handlers_duplicates_and_empty_events() {
    let f = Fixture::new();
    let path = f.home.join("hooks.json");
    let user = json!({"hooks":[
        {"type":"command","command":"echo --codey-subagent-gate-hook"},
        {"type":"command","command":"codey --codey-subagent-gate-hook","commandWindows":"& 'custom.exe' --mine"}
    ]});
    let original = json!({"hooks":{"SessionStart":[user],"PreCompact":[]}});
    fs::write(&path, original.to_string()).unwrap();
    f.apply(false, true, true).unwrap();
    let mut doc: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(doc["hooks"]["SessionStart"][0], user);
    let mut edited = doc["hooks"]["SessionStart"][1].clone();
    edited["hooks"][0]["timeout"] = json!(30);
    doc["hooks"]["SessionStart"][1] = edited.clone();
    let added = doc["hooks"]["Stop"][0].clone();
    doc["hooks"]["Stop"]
        .as_array_mut()
        .unwrap()
        .push(added.clone());
    fs::write(&path, doc.to_string()).unwrap();
    f.restore();
    let restored: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        restored,
        json!({"hooks":{
            "SessionStart":[user, edited], "PreCompact":[], "Stop":[added]
        }})
    );
}

#[test]
fn malformed_olem_inputs_leave_original_files_unmodified() {
    let f = Fixture::new();
    let original = br#"{"hooks":{"PreCompact":"custom"}}"#;
    fs::write(f.home.join("hooks.json"), original).unwrap();
    assert!(f.status().is_err());
    let applied = f.apply(false, true, false).unwrap();
    assert_inactive(&applied);
    assert!(applied.olem_startup_error.unwrap().contains("PreCompact"));
    f.restore();
    assert!(!f.marker.exists());
    assert_inactive(&f.apply(false, false, false).unwrap());
    f.restore();
    assert_eq!(fs::read(f.home.join("hooks.json")).unwrap(), original);
}

#[test]
fn status_distinguishes_external_servers_from_conflicts_and_unrelated_paths() {
    let f = Fixture::new();
    let modified = std::time::SystemTime::now();
    let status = |config: &str| {
        let path = f.home.join("config.toml");
        fs::write(&path, config).unwrap();
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        f.status().unwrap()
    };
    let other = status(
        r#"[mcp_servers.filesystem]
command="files"
args=["/work/olem"]
[mcp_servers.docs]
command="npx"
args=["-y", "@modelcontextprotocol/server-filesystem", "/work/olem"]
[mcp_servers.tools]
command="node"
args=["/tools/other.cjs", "/work/olem"]
"#,
    );
    assert!(!other.user_configured);
    assert!(!other.available);
    assert!(!other.can_enable());
    assert!(other.version.is_none());
    for config in [
        "[mcp_servers.olem]\ncommand='other'",
        "[mcp_servers.mine]\ncommand='olem'\nenabled=false",
    ] {
        let conflict = status(config);
        assert!(conflict.user_configured);
        assert!(!conflict.external_server_enabled);
    }
    let external = status("[mcp_servers.files]\ncommand='olem'\nargs=['mcp']");
    assert!(external.user_configured && external.external_server_enabled);
    assert_eq!(external.server_id.as_deref(), Some("files"));
}

#[test]
fn existing_olemer_package_hook_with_its_own_host_flag_is_respected() {
    let f = Fixture::new();
    let user = json!({"hooks":{"PreCompact":[{"hooks":[{"type":"command",
        "command":"npx --yes @olemer/cli@1.2.3   hook pre-compact --host=codex"}]}]}});
    let path = f.home.join("hooks.json");
    fs::write(&path, user.to_string()).unwrap();
    assert_inactive(&f.apply(false, true, false).unwrap());
    f.restore();
    assert_eq!(fs::read_to_string(path).unwrap(), user.to_string());
}

#[test]
fn only_live_lease_can_claim_hooks_at_the_bundled_path() {
    let f = Fixture::new();
    let status = || f.status().unwrap();
    let path = f.home.join("hooks.json");
    f.apply(false, true, false).unwrap();
    assert!(!status().user_configured);
    let managed = fs::read(&path).unwrap();
    f.restore();
    fs::write(&path, &managed).unwrap();
    assert!(status().user_configured);
    assert_inactive(&f.apply(false, true, false).unwrap());
    f.restore();
    assert_eq!(fs::read(path).unwrap(), managed);
}

#[test]
fn malformed_hook_roots_block_registration_without_modifying_user_files() {
    let f = Fixture::new();
    for hooks in [
        "[]",
        "null",
        r#"{"hooks":"invalid"}"#,
        r#"{"hooks":{"PreCompact":[{"hooks":[42]}]}}"#,
    ] {
        let path = f.home.join("hooks.json");
        fs::write(&path, hooks).unwrap();
        assert!(f.status().is_err());
        assert_inactive(&f.apply(false, true, false).unwrap());
        f.restore();
        assert_eq!(fs::read_to_string(path).unwrap(), hooks);
        assert!(!f.marker.exists());
    }
}

#[test]
fn subagents_without_olem_skip_missing_direct_namespaces() {
    for config in [
        "[features]\nhooks = true\n",
        "[features]\ncode_mode = { enabled = true }\n",
    ] {
        let f = Fixture::new();
        let path = f.home.join("config.toml");
        fs::write(&path, config).unwrap();
        let applied = f.apply(false, false, true).unwrap();
        assert!(
            !applied.runtime_config_overrides.iter().any(|entry| {
                entry.starts_with("features.code_mode.direct_only_tool_namespaces=")
            })
        );
        f.restore();
        assert_eq!(fs::read_to_string(path).unwrap(), config);
    }
}

#[test]
fn direct_namespace_preserves_boolean_code_mode_and_other_services() {
    let f = Fixture::new();
    for (mode, expected) in [
        ("true", vec!["mcp__olem"]),
        ("false", vec!["mcp__olem"]),
        (
            r#"{direct_only_tool_namespaces=["one","mcp__olem","two","mcp__olem"]}"#,
            vec!["one", "mcp__olem", "two"],
        ),
    ] {
        let config = format!("[features]\ncode_mode = {mode}\n");
        fs::write(f.home.join("config.toml"), &config).unwrap();
        let applied = f.apply(false, true, false).unwrap();
        let namespaces = override_value(&applied, "features.code_mode.direct_only_tool_namespaces");
        assert_eq!(
            namespaces
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>(),
            expected
        );
        assert!(
            !applied
                .runtime_config_overrides
                .iter()
                .any(|entry| entry.starts_with("features.code_mode.enabled="))
        );
        f.restore();
        assert_eq!(
            fs::read_to_string(f.home.join("config.toml")).unwrap(),
            config
        );
    }
}

#[test]
fn role_refresh_uses_running_olem_even_when_pending_settings_differ() {
    for active in [true, false] {
        let f = Fixture::new();
        f.apply(true, active, true).unwrap();
        let hooks = fs::read(f.home.join("hooks.json")).unwrap();
        let mut config = CodeyConfig {
            subagent_optimization: true,
            olem_enabled: !active,
            ..CodeyConfig::default()
        };
        let role = crate::config::SUBAGENT_ROLE_WORKER;
        let worker = runtime_agent_path(&f.marker.with_file_name(CODEY_CONSTRAINTS_DIR), role);
        for model in ["test-worker-1", "test-worker-2"] {
            config.subagent_roles.get_mut(role).unwrap().model = model.into();
            assert!(
                reconcile_runtime_subagent_roles_at(&config, &f.marker)
                    .unwrap()
                    .repaired
            );
            let restored = fs::read_to_string(&worker).unwrap();
            assert!(restored.contains(model));
            assert_eq!(restored.contains("olem_explore"), active);
            let state: RuntimeConfigLease =
                serde_json::from_slice(&fs::read(&f.marker).unwrap()).unwrap();
            assert_eq!(state.olem_command.as_ref(), active.then_some(&f.binary));
            assert_eq!(fs::read(f.home.join("hooks.json")).unwrap(), hooks);
        }
        f.restore();
        assert!(!f.home.join("hooks.json").exists());
    }
}

#[test]
fn failed_role_commit_rolls_back_the_lease_and_keeps_olem_hooks_and_permissions() {
    let f = Fixture::new();
    f.apply(true, true, true).unwrap();
    let mut config = CodeyConfig {
        subagent_optimization: true,
        olem_enabled: false,
        ..CodeyConfig::default()
    };
    let role = crate::config::SUBAGENT_ROLE_WORKER;
    config.subagent_roles.get_mut(role).unwrap().model = "replacement-model".into();
    let dir = f.marker.with_file_name(CODEY_CONSTRAINTS_DIR);
    let worker = runtime_agent_path(&dir, role);
    let (policy, pending) = crate::subagent_gate::runtime_subagent_policy_paths(&f.home);
    let files = [
        f.marker.clone(),
        f.home.join("hooks.json"),
        worker.clone(),
        policy,
        pending.clone(),
    ];
    let snapshot = || files.each_ref().map(|path| read_optional(path).unwrap());
    let before = snapshot();
    let error =
        runtime_role_transaction::refresh_with_commit(&config, &f.marker, None, |_, _, _| {
            assert!(pending.is_file());
            assert_ne!(fs::read(&f.marker).unwrap(), *before[0].as_ref().unwrap());
            let updated = fs::read_to_string(&worker).unwrap();
            assert!(updated.contains("replacement-model") && updated.contains("olem_explore"));
            anyhow::bail!("simulate failed policy commit")
        })
        .unwrap_err();
    assert!(error.to_string().contains("已恢复原配置"), "{error:#}");
    assert_eq!(snapshot(), before);
    assert!(!f.status().unwrap().user_configured);
    f.restore();
    assert!(!f.home.join("hooks.json").exists());
}

#[cfg(unix)]
#[test]
#[ignore = "需指定 CODEY_TEST_OLEM，使用本机 Codex、Python 3 和 Rust 工具链"]
fn native_olem_with_codey_runtime() {
    use std::os::unix::fs::PermissionsExt;
    let source = PathBuf::from(std::env::var_os("CODEY_TEST_OLEM").expect("CODEY_TEST_OLEM"));
    assert!(source.is_absolute() && source.is_file());
    assert_ne!(source.metadata().unwrap().permissions().mode() & 0o111, 0);
    let f = Fixture::new();
    fs::create_dir_all(f.binary.parent().unwrap()).unwrap();
    fs::copy(&source, &f.binary).unwrap();
    let original = "[analytics]\nenabled=false\n[feedback]\nenabled=false\n[hooks.state.user]\ntrusted_hash='sha256:user'\n[features]\ncode_mode=true\n";
    let project = f.home.with_file_name("项目 独立配置");
    let dir = project.join(".codex");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::write(
        dir.join("config.toml"),
        "[mcp_servers.olem]\nurl='http://127.0.0.1:1/mcp'\n",
    )
    .unwrap();
    fs::write(
        dir.join("hooks.json"),
        json!({"hooks":{"SessionStart":[{"hooks":[{
            "type":"command","command":"olem hook session-start --host codex"
        }]}]}})
        .to_string(),
    )
    .unwrap();
    for (router, project_server) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut config = original.to_owned();
        if project_server {
            config.push_str(&format!(
                "[projects.{}]\ntrust_level='trusted'\n",
                serde_json::to_string(&project).unwrap()
            ));
        }
        fs::write(f.home.join("config.toml"), &config).unwrap();
        let applied = f.apply(router, true, false).unwrap();
        assert_eq!(applied.olem_active, !project_server);
        let overrides = f.home.join("overrides.json");
        fs::write(
            &overrides,
            serde_json::to_vec(&applied.runtime_config_overrides).unwrap(),
        )
        .unwrap();
        let status = std::process::Command::new("python3")
            .arg("-IB")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/native-olem-compat.py"))
            .arg(&overrides)
            .args(project_server.then_some(&project))
            .status()
            .unwrap();
        f.restore();
        assert_eq!(
            fs::read_to_string(f.home.join("config.toml")).unwrap(),
            config
        );
        assert!(!f.home.join("hooks.json").exists());
        assert!(status.success(), "Olem 原生联调失败，local_router={router}");
    }
}

#[test]
fn upgrade_retires_stale_hooks_even_without_new_hooks_and_preserves_a_backup() {
    for active in [false, true] {
        let f = Fixture::new();
        let path = f.home.join("hooks.json");
        let user = json!({"type":"command","command":"echo --codey-fastctx-route-hook"});
        let mixed = json!({"type":"command","command":"codey --codey-fastctx-route-hook",
            "commandWindows":"& 'C:\\User Files\\myscript.exe' --custom"});
        let stale = json!({"type":"command","timeout":5,
            "command":"'/My Apps/Codey.app/Contents/MacOS/codey' --codey-fastctx-route-hook",
            "commandWindows":"& 'C:\\My Apps\\Codey.exe' --codey-fastctx-route-hook"});
        let combined =
            json!({"type":"command","command":"codey --codey-subagent-gate-hook-with-fastctx"});
        let raw = json!({"description":"preserve","hooks":{"PreToolUse":[
            {"matcher":"*","hooks":[combined]},
            {"matcher":"Bash","hooks":[user,stale,mixed]}
        ]}})
        .to_string();
        fs::write(&path, &raw).unwrap();
        let applied = f.apply(false, active, active).unwrap();
        assert_eq!(applied.olem_active, active);
        let state: RuntimeConfigLease =
            serde_json::from_slice(&fs::read(&f.marker).unwrap()).unwrap();
        assert_eq!(
            fs::read_to_string(state.backup_dir.join("hooks-before-migration.json")).unwrap(),
            raw
        );
        let live: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            live["hooks"]["PreToolUse"][0]["hooks"],
            json!([user, mixed])
        );
        f.restore();
        let restored: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            restored,
            json!({"description":"preserve","hooks":{"PreToolUse":[
                {"matcher":"Bash","hooks":[user,mixed]}
            ]}})
        );
    }
}

#[cfg(unix)]
#[test]
fn linked_hook_files_are_not_replaced_on_startup_or_restore() {
    let f = Fixture::new();
    let path = f.home.join("hooks.json");
    let own = f.home.join("my-hooks.json");
    fs::write(&own, "{}").unwrap();
    std::os::unix::fs::symlink(&own, &path).unwrap();
    assert!(f.status().is_err());
    assert_inactive(&f.apply(false, true, false).unwrap());
    f.restore();
    assert!(!f.marker.exists());
    assert_inactive(&f.apply(false, false, false).unwrap());
    f.restore();
    assert!(path.is_symlink());
    assert!(f.apply(false, true, true).is_err());
    assert!(!f.marker.exists());
    fs::remove_file(&path).unwrap();
    f.apply(false, true, false).unwrap();
    let managed = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&own, &path).unwrap();
    assert!(restore_runtime_config_at(&f.home, &f.marker, false).is_err());
    assert!(path.is_symlink());
    assert!(f.marker.is_file());
    assert_eq!(fs::read_to_string(&own).unwrap(), "{}");
    fs::remove_file(&path).unwrap();
    fs::write(&path, managed).unwrap();
    f.restore();
}

#[test]
fn detects_wrapped_mcp_launchers_and_hook_options_without_matching_other_commands() {
    for config in [
        r#"[mcp_servers.tool]
command = "/bin/zsh"
args = ["-lc", "exec '/Applications/My Tools/olem' mcp --global"]"#,
        r#"[mcp_servers.tool]
command = "powershell.exe"
args = ["-NoProfile", "-Command", "& 'C:\\User Files\\olem.exe' mcp --global"]"#,
        r#"[mcp_servers.tool]
command = "cmd.exe"
args = ["/d", "/c", "npx", "-y", "@olemer/cli", "mcp"]"#,
        r#"[mcp_servers.tool]
command = "/usr/bin/env"
args = ["FOO=1", "npx", "-y", "@olemer/cli@latest", "mcp"]"#,
    ] {
        let doc = parse_document(config).unwrap();
        assert_eq!(
            olem::configured_server(&doc).unwrap(),
            Some(("tool", true)),
            "{config}"
        );
    }
    for (command, expected) in [
        ("olem hook --host codex session-start", true),
        (
            "olem hook session-start --root '/work/My repo' --host=codex",
            true,
        ),
        (
            "env LANG=C npx --yes @olemer/cli hook session-start --host codex",
            true,
        ),
        (
            "node '/work/My scripts/olem.cjs' hook session-start --host codex",
            true,
        ),
        (
            r#"& 'C:\User Files\Kim''s\olem.exe' hook --root 'C:\project' session-start --host codex"#,
            true,
        ),
        ("sh -c 'exec olem hook --host codex session-start'", true),
        ("echo 'olem hook session-start --host codex'", false),
        (
            r#"cmd.exe /c "C:\My Tools\olem.exe" hook session-start --host codex"#,
            true,
        ),
        (
            "pwsh -NoProfile -Command olem hook session-start --host codex",
            true,
        ),
        (
            "other --path /work/olem hook session-start --host codex",
            false,
        ),
        (
            "olem hook --root session-start pre-compact --host codex",
            false,
        ),
        (
            "node /tools/other.cjs /work/olem hook session-start --host codex",
            false,
        ),
    ] {
        let data =
            json!({"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":command}]}]}})
                .to_string();
        assert_eq!(
            olem::has_user_hooks(&DocumentMut::new(), Some(data.as_bytes()), None).unwrap(),
            expected,
            "{command}"
        );
    }
}

#[test]
fn runtime_only_claims_one_unmodified_hook_per_event_and_keeps_user_matchers() {
    let f = Fixture::new();
    let path = f.home.join("hooks.json");
    f.apply(false, true, false).unwrap();
    let mut doc: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut customized = doc["hooks"]["SessionStart"][0].clone();
    customized["matcher"] = json!("resume");
    doc["hooks"]["SessionStart"]
        .as_array_mut()
        .unwrap()
        .insert(0, customized.clone());
    let duplicate = doc["hooks"]["PreCompact"][0].clone();
    doc["hooks"]["PreCompact"]
        .as_array_mut()
        .unwrap()
        .push(duplicate.clone());
    fs::write(&path, doc.to_string()).unwrap();
    assert!(f.status().unwrap().user_configured);
    f.restore();
    let restored: Json = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(
        restored,
        json!({"hooks":{"SessionStart":[customized],"PreCompact":[duplicate]}})
    );
}

fn register_project(f: &Fixture, root: &Path, trust: &str) {
    fs::write(
        f.home.join("config.toml"),
        format!(
            "[projects.{}]\ntrust_level='{trust}'\n",
            serde_json::to_string(root).unwrap()
        ),
    )
    .unwrap();
}

#[test]
fn trusted_project_conflicts_are_read_only_and_never_reported_as_global_servers() {
    let f = Fixture::new();
    let project = f.home.with_file_name("My 项目");
    let dir = project.join(".codex");
    fs::create_dir_all(&dir).unwrap();
    register_project(&f, &project, "trusted");
    let global = fs::read(f.home.join("config.toml")).unwrap();
    for (name, contents, id) in [
        (
            "config.toml",
            "[mcp_servers.olem]\nurl='http://127.0.0.1:1/mcp'",
            Some("olem"),
        ),
        (
            "config.toml",
            "[mcp_servers.tools]\ncommand='olem'\nargs=['mcp']",
            Some("tools"),
        ),
        (
            "config.toml",
            "[mcp_servers.olem]\ncommand='other'\nenabled=false",
            Some("olem"),
        ),
        (
            "config.toml",
            "[[hooks.SessionStart]]\nhooks=[{command='olem hook session-start --host codex'}]",
            None,
        ),
        (
            "hooks.json",
            r#"{"hooks":{"PreCompact":[{"hooks":[{"command":"olem hook pre-compact --host codex"}]}]}}"#,
            None,
        ),
    ] {
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        let status = f.status().unwrap();
        assert_eq!(status.project_name.as_deref(), Some("My 项目"));
        assert_eq!(status.server_id.as_deref(), id);
        assert!(status.user_configured && !status.detection_failed);
        assert!(!status.external_server_enabled);
        for router in [false, true] {
            assert_inactive(&f.apply(router, true, false).unwrap());
            assert!(!f.home.join("hooks.json").exists());
            f.restore();
            assert_eq!(fs::read_to_string(&path).unwrap(), contents);
            assert_eq!(fs::read(f.home.join("config.toml")).unwrap(), global);
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_file(path).unwrap();
    }
    assert!(f.apply(false, true, false).unwrap().olem_active);
    f.restore();
}

#[test]
fn unrelated_untrusted_and_missing_projects_do_not_block_olem() {
    let f = Fixture::new();
    let project = f.home.with_file_name("repo");
    let dir = project.join(".codex");
    register_project(&f, &project, "trusted");
    assert!(f.apply(false, true, false).unwrap().olem_active);
    f.restore();
    assert!(!project.exists());
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.toml"), "[mcp_servers.files]\ncommand='ls'").unwrap();
    assert!(f.apply(false, true, false).unwrap().olem_active);
    f.restore();
    register_project(&f, &project, "untrusted");
    fs::write(
        dir.join("config.toml"),
        "[mcp_servers.olem]\ncommand='other'",
    )
    .unwrap();
    assert!(f.apply(false, true, false).unwrap().olem_active);
    f.restore();
    register_project(&f, &project, "trusted");
    let mut config = fs::read_to_string(f.home.join("config.toml")).unwrap();
    config.push_str("[mcp_servers.global]\ncommand='olem'\n");
    fs::write(f.home.join("config.toml"), config).unwrap();
    let status = f.status().unwrap();
    assert!(status.external_server_enabled);
    assert_eq!(status.server_id.as_deref(), Some("global"));
    assert_eq!(status.project_name, None);
}

#[test]
fn unsafe_project_files_block_only_embedded_olem() {
    let f = Fixture::new();
    let project = f.home.with_file_name("repo");
    let dir = project.join(".codex");
    register_project(&f, &project, "trusted");
    fs::create_dir_all(&dir).unwrap();
    let verify = || {
        let status = f.status().unwrap();
        assert!(status.detection_failed && !status.user_configured);
        assert_eq!(status.project_name.as_deref(), Some("repo"));
        assert_inactive(&f.apply(false, true, true).unwrap());
        assert!(f.home.join("hooks.json").exists());
        f.restore();
    };
    fs::write(dir.join("config.toml"), "invalid = [").unwrap();
    verify();
    fs::remove_file(dir.join("config.toml")).unwrap();
    fs::write(dir.join("hooks.json"), "[]").unwrap();
    verify();
    #[cfg(unix)]
    {
        fs::remove_file(dir.join("hooks.json")).unwrap();
        let outside = project.join("user.json");
        fs::write(&outside, "{}").unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("hooks.json")).unwrap();
        verify();
        assert!(dir.join("hooks.json").is_symlink());
        assert_eq!(fs::read_to_string(outside).unwrap(), "{}");
    }
}

#[test]
fn unmanage_olem_preserves_empty_untouched_hooks_and_project_dir_cleanliness() {
    let f = Fixture::new();
    let project = f.home.with_file_name("clean-repo");
    let dir = project.join(".codex");
    register_project(&f, &project, "trusted");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("config.toml"),
        "[mcp_servers.olem]\ncommand = 'olem'\nargs = ['mcp']\n",
    )
    .unwrap();
    fs::write(
        f.home.join("hooks.json"),
        serde_json::json!({
            "hooks": {
                "SessionStart": [],
                "PreCompact": [{"hooks": [{"type": "command", "command": "olem hook pre-compact"}]}]
            }
        })
        .to_string(),
    )
    .unwrap();

    let report = unmanage_olem_at(&f.home, &f.marker).unwrap();
    assert!(report.changed());
    let hooks: serde_json::Value =
        serde_json::from_slice(&fs::read(f.home.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(hooks["hooks"]["SessionStart"], serde_json::json!([]));
    assert!(hooks["hooks"].get("PreCompact").is_none());
    assert!(!dir.join("config.toml.lock").exists());
    assert!(!dir.join("config.toml.bak").exists());

    #[cfg(unix)]
    {
        let outside = project.join("outside.toml");
        fs::write(&outside, "[mcp_servers.olem]\ncommand = 'olem'\n").unwrap();
        fs::remove_file(dir.join("config.toml")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("config.toml")).unwrap();
        assert!(unmanage_olem_at(&f.home, &f.marker).is_err());
        assert!(dir.join("config.toml").is_symlink());
        assert!(fs::read_to_string(&outside).unwrap().contains("olem"));
    }
}
