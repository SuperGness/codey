use super::*;
use std::collections::HashMap;
use std::path::Path;

#[test]
fn packaged_activation_detects_a_reused_process_id() {
    let existing_process_ids = HashSet::from([41_u32, 42_u32]);

    assert!(activation_reused_existing_process(
        &existing_process_ids,
        42
    ));
    assert!(!activation_reused_existing_process(
        &existing_process_ids,
        43
    ));
}

#[test]
fn process_creation_identity_rejects_pid_reuse_when_timestamps_are_available() {
    assert!(process_creation_identity_matches(Some(100), Some(100)));
    assert!(!process_creation_identity_matches(Some(100), Some(101)));
    assert!(process_creation_identity_matches(Some(100), None));
    assert!(process_creation_identity_matches(None, Some(101)));
}

#[test]
fn windows_stop_survivors_match_targets_by_creation_identity() {
    let mut expected = HashMap::new();
    expected.insert(10, Some(100));
    expected.insert(11, Some(101));
    expected.insert(12, None);
    let targets = HashSet::from([10, 11, 12, 13]);
    let current = vec![
        (10, "ChatGPT.exe".to_string(), Some(100)),
        // A recycled pid no longer matches the process we tried to stop.
        (11, "ChatGPT.exe".to_string(), Some(999)),
        // The snapshot had no identity. Even if a timestamp is now available,
        // keep waiting without passing that new identity to retry termination.
        (12, "codex.exe".to_string(), Some(777)),
        // Processes outside the pre-termination snapshot are never ours.
        (13, "unrelated.exe".to_string(), None),
    ];

    let survivors = windows_stop_survivors(&expected, &current, &targets);
    assert_eq!(
        survivors,
        vec![
            (10, "ChatGPT.exe".to_string(), Some(100)),
            (12, "codex.exe".to_string(), None),
        ]
    );
}

#[test]
fn windows_owned_process_ids_include_descendants_from_snapshot() {
    let app_dir = Path::new(r"C:\Users\kim\AppData\Local\OpenAI Codex");
    let owned_executable = Path::new(r"C:\Users\kim\AppData\Local\OpenAI Codex\ChatGPT.exe");
    let unrelated_executable = Path::new(r"C:\Other\ChatGPT.exe");
    let processes = [
        (10, 0, Some(owned_executable)),
        (11, 10, None),
        (12, 11, None),
        (13, 0, Some(unrelated_executable)),
        (14, 13, None),
    ];

    let process_ids = windows_owned_process_ids_from_snapshot(app_dir, None, processes);

    assert!(process_ids.contains(&10));
    assert!(process_ids.contains(&11));
    assert!(process_ids.contains(&12));
    assert!(!process_ids.contains(&13));
    assert!(!process_ids.contains(&14));
}

#[test]
fn windows_stop_failure_summary_lists_surviving_executables() {
    let remaining = vec![
        (10, "ChatGPT.exe".to_string(), Some(100)),
        (11, "codex.exe".to_string(), Some(101)),
    ];
    assert_eq!(
        windows_stop_failure_summary(&remaining),
        "2 个进程仍在运行：ChatGPT.exe(10)、codex.exe(11)",
    );

    let many = (0..7)
        .map(|index| (100 + index, "helper.exe".to_string(), None))
        .collect::<Vec<_>>();
    let summary = windows_stop_failure_summary(&many);
    assert!(summary.starts_with("7 个进程仍在运行："));
    assert!(summary.ends_with("等共 7 个"));
}

#[test]
fn windows_stop_tracking_absorbs_late_descendants() {
    let mut process_ids = HashSet::from([10]);

    windows_extend_tracked_descendants_from_snapshot(
        &mut process_ids,
        vec![(10, 0, None), (11, 10, None), (12, 11, None), (20, 0, None)],
    );

    assert_eq!(process_ids, HashSet::from([10, 11, 12]));
}

#[test]
fn official_provider_inherits_the_codex_builtin_model_catalog() {
    assert!(!should_install_codey_model_catalog(true, true, false));
    assert!(!should_install_codey_model_catalog(true, false, false));
}

#[test]
fn third_party_provider_installs_the_codey_model_catalog_when_available() {
    assert!(should_install_codey_model_catalog(false, true, false));
    assert!(!should_install_codey_model_catalog(false, false, false));
}

#[tokio::test]
async fn single_official_route_installs_the_synchronized_speed_catalog() {
    let home = tempfile::tempdir().unwrap();
    let runtime = home.path().join("test-codex");
    std::fs::write(&runtime, "test runtime").unwrap();
    let mut profile = ProviderProfile::new("Official");
    profile.source_provider_id = Some("openai".into());
    profile.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    profile.normalize();
    let model = "next-release";
    let entry = serde_json::json!({
        "slug": model, "description": "Next release", "base_instructions": "Instructions",
        "service_tiers": [{"id": "ultrafast", "name": "Express", "description": "Fastest"}]
    });
    model_catalog::merge_account_runtime_models(
        home.path(),
        std::slice::from_ref(&entry),
        runtime.to_str().unwrap(),
    )
    .unwrap();
    let selected = std::collections::BTreeMap::from([("openai".into(), vec![model.into()])]);
    let mut config = CodeyConfig {
        active_profile_id: profile.id.clone(),
        profiles: vec![profile],
        official_account_available_this_launch: true,
        selected_models_by_provider: selected.clone(),
        upstream_models_by_provider: selected,
        ..CodeyConfig::default()
    }
    .normalize();
    let declaration = model_catalog::ModelSpeedTiers::from_model(&entry).unwrap();
    config.upstream_speed_tiers_by_provider.insert(
        "openai".into(),
        std::collections::BTreeMap::from([(model.into(), declaration)]),
    );
    for declared in [true, false] {
        if !declared {
            config
                .upstream_speed_tiers_by_provider
                .get_mut("openai")
                .unwrap()
                .clear();
        }
        let startup =
            prepare_startup_model_catalog(&config, &config.profiles[0], home.path(), &runtime)
                .await
                .unwrap();
        assert!(startup.use_official_catalog);
        let required =
            crate::codex_config::runtime_required_catalog_models(&config, home.path(), true);
        let path =
            crate::codex_config::runtime_model_catalog_path(home.path(), true, None, &required)
                .unwrap()
                .unwrap();
        let catalog: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let row = catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["slug"] == model)
            .unwrap();
        assert_eq!(
            row["service_tiers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tier| tier["id"] == "ultrafast"),
            declared
        );
    }
}

#[tokio::test]
async fn single_official_route_installs_the_synchronized_context_default() {
    let home = tempfile::tempdir().unwrap();
    let runtime = home.path().join("test-codex");
    std::fs::write(&runtime, "test runtime").unwrap();
    let mut profile = ProviderProfile::new("Official");
    profile.source_provider_id = Some("openai".into());
    profile.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    profile.normalize();
    let model = "next-release";
    let selected = std::collections::BTreeMap::from([("openai".into(), vec![model.into()])]);
    let config = CodeyConfig {
        active_profile_id: profile.id.clone(),
        profiles: vec![profile],
        official_account_available_this_launch: true,
        selected_models_by_provider: selected.clone(),
        upstream_models_by_provider: selected,
        ..CodeyConfig::default()
    }
    .normalize();

    for (capacity, expected_window, expected_install) in
        [(272_000, 272_000, false), (872_000, 400_000, true)]
    {
        let entry = serde_json::json!({
            "slug": model, "description": "Next release", "base_instructions": "Instructions",
            "context_window": 272_000, "max_context_window": capacity,
        });
        model_catalog::merge_account_runtime_models(
            home.path(),
            &[entry],
            runtime.to_str().unwrap(),
        )
        .unwrap();
        let startup =
            prepare_startup_model_catalog(&config, &config.profiles[0], home.path(), &runtime)
                .await
                .unwrap();
        assert_eq!(startup.use_official_catalog, expected_install);
        let catalog: serde_json::Value = serde_json::from_slice(
            &std::fs::read(home.path().join(model_catalog::relative_path())).unwrap(),
        )
        .unwrap();
        assert_eq!(catalog["models"][0]["context_window"], expected_window);
        let metadata = model_catalog::context_metadata_for_config(home.path(), &config).unwrap();
        assert_eq!(metadata[model]["context_window"], expected_window);
    }
}

#[tokio::test]
async fn custom_context_cold_start_can_retry_after_restoring_defaults() {
    let home = tempfile::tempdir().unwrap();
    let mut official = ProviderProfile::new("Official");
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let mut config = CodeyConfig {
        local_router_enabled: true,
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        official_account_available_this_launch: true,
        selected_models_by_provider: std::collections::BTreeMap::from([(
            "openai".into(),
            vec!["gpt-5.6-sol".into()],
        )]),
        ..CodeyConfig::default()
    }
    .normalize();
    config.model_context_by_provider.insert(
        "openai".into(),
        std::collections::BTreeMap::from([(
            "gpt-5.6-sol".into(),
            crate::config::ModelContextConfig {
                context_window_tokens: 256_000,
                auto_compact_token_limit: None,
                reserve_output_tokens: None,
            },
        )]),
    );
    let error =
        prepare_startup_model_catalog(&config, &config.profiles[0], home.path(), home.path())
            .await
            .err()
            .unwrap();
    assert_eq!(
        error.to_string(),
        model_catalog::CUSTOM_CONTEXT_CATALOG_UNAVAILABLE
    );
    assert!(error.is::<model_catalog::ContextBudgetCatalogError>());
    config.model_context_by_provider.clear();
    let startup =
        prepare_startup_model_catalog(&config, &config.profiles[0], home.path(), home.path())
            .await
            .unwrap();
    assert!(!startup.use_official_catalog);
}

#[tokio::test]
async fn disabled_official_route_does_not_install_an_empty_model_catalog() {
    let home = tempfile::tempdir().unwrap();
    let mut official = ProviderProfile::new("Official");
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.enabled = false;
    official.normalize();
    let config = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        official_account_available_this_launch: true,
        selected_models_by_provider: std::collections::BTreeMap::from([(
            "openai".into(),
            vec!["gpt-5.6-sol".into()],
        )]),
        upstream_models_by_provider: std::collections::BTreeMap::from([(
            "openai".into(),
            vec!["gpt-5.6-sol".into()],
        )]),
        default_model: "openai/gpt-5.6-sol".into(),
        ..CodeyConfig::default()
    }
    .normalize();

    let startup =
        prepare_startup_model_catalog(&config, &config.profiles[0], home.path(), home.path())
            .await
            .unwrap();

    assert!(!startup.use_official_catalog);
    assert!(startup.model_state.official_models.is_empty());
    assert!(startup.model_state.third_party_models.is_empty());
    assert!(runtime_default_model(&config, true, &startup.model_state).is_none());
    let catalog: serde_json::Value = serde_json::from_slice(
        &std::fs::read(home.path().join(model_catalog::relative_path())).unwrap(),
    )
    .unwrap();
    assert_eq!(catalog["models"], serde_json::json!([]));

    let mut unavailable = config;
    unavailable.official_account_available_this_launch = false;
    assert!(!resolve_startup_profile(&unavailable).unwrap().enabled);

    let mut custom = ProviderProfile::new("Custom");
    custom.id = "custom".into();
    custom.base_url = "https://custom.example/v1".into();
    custom.api_key = "test-key".into();
    custom.api_key_configured = true;
    custom.normalize();
    unavailable.active_profile_id = custom.id.clone();
    unavailable.profiles.push(custom);
    unavailable = unavailable.normalize();
    assert_eq!(unavailable.runtime_catalog_models(), (vec![], vec![]));

    // Repeat with the previous empty file still present, as on the affected host.
    for _ in 0..2 {
        let startup = prepare_startup_model_catalog(
            &unavailable,
            &unavailable.profiles[1],
            home.path(),
            home.path(),
        )
        .await
        .unwrap();
        assert!(!startup.use_official_catalog);
        assert!(startup.model_state.third_party_models.is_empty());
    }
}

#[test]
fn empty_default_route_can_start_without_an_api_url() {
    let config = CodeyConfig::default();
    let startup = resolve_startup_profile(&config).unwrap();
    assert!(startup.is_unconfigured_default());
    assert!(startup.enabled);
    assert!(startup.validate().is_err());
}

#[tokio::test]
async fn startup_fallback_removes_search_from_a_stale_chat_route_catalog() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join(model_catalog::relative_path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    #[cfg(windows)]
    let catalog_runtime = {
        let executable = home.path().join("Codex.exe");
        std::fs::write(&executable, b"fake runtime").unwrap();
        executable
    };
    #[cfg(not(windows))]
    let catalog_runtime = home.path().to_path_buf();
    let runtime_metadata = std::fs::metadata(&catalog_runtime).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "codey_runtime_source": {
                "path": catalog_runtime.canonicalize().unwrap(),
                "len": runtime_metadata.len(),
                "modified": runtime_metadata.modified().unwrap(),
            },
            "models": [{
                "slug": "route-chat/gpt-5.6-sol",
                "display_name": "Chat / GPT-5.6-Sol",
                "description": "Third-party API model",
                "base_instructions": "test instructions",
                "codey_source": "third_party",
                "supports_search_tool": true,
                "web_search_tool_type": "text_and_image"
            }]
        }))
        .unwrap(),
    )
    .unwrap();

    let mut route = ProviderProfile::new("Chat route");
    route.id = "route-chat".into();
    route.base_url = "https://chat.example/v1".into();
    route.api_key = "secret".into();
    route.api_key_configured = true;
    route.upstream_protocol = crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    route.normalize();
    let mut config = CodeyConfig {
        local_router_enabled: true,
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    config
        .upstream_models_by_provider
        .insert("route-chat".into(), vec!["gpt-5.6-sol".into()]);
    config
        .selected_models_by_provider
        .insert("route-chat".into(), vec!["gpt-5.6-sol".into()]);
    config = config.normalize();

    let startup =
        prepare_startup_model_catalog(&config, &config.profiles[0], home.path(), home.path())
            .await
            .unwrap();

    assert!(startup.use_official_catalog);
    let catalog: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(catalog["models"][0].get("supports_search_tool").is_none());
    assert!(catalog["models"][0].get("web_search_tool_type").is_none());
}

#[test]
fn generated_catalog_uses_the_route_aware_default_selector() {
    let config = CodeyConfig {
        default_model: "route-a/shared-model".into(),
        ..CodeyConfig::default()
    };
    let state = model_catalog::ModelSelectionState {
        default_model: "shared-model".into(),
        ..model_catalog::ModelSelectionState::default()
    };

    assert_eq!(
        runtime_default_model(&config, true, &state).as_deref(),
        Some("route-a/shared-model")
    );
    assert_eq!(
        runtime_default_model(&config, false, &state).as_deref(),
        Some("shared-model")
    );

    let mut official = ProviderProfile::new("Official");
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let mut official_config = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        default_model: "openai/gpt-5.6-sol".into(),
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    };
    official_config
        .selected_models_by_provider
        .insert("openai".into(), vec!["gpt-5.6-sol".into()]);
    assert_eq!(
        runtime_default_model(&official_config, true, &state).as_deref(),
        Some("gpt-5.6-sol")
    );
}

#[test]
fn subagent_runtime_models_use_route_aware_aliases() {
    let config = CodeyConfig::default();
    let target = |provider: &str, model: &str, official: bool| RuntimeModelTarget {
        route_id: provider.into(),
        provider_id: provider.into(),
        alias: local_router::model_alias(provider, model),
        request_provider_id: ROUTER_PROVIDER_ID.into(),
        request_model: model.into(),
        upstream_model: model.into(),
        official,
    };
    let targets = vec![
        target("route-b", "shared-model", false),
        target("route-b", "vendor/model", false),
        target("openai", "gpt-5.6-sol", true),
    ];
    for (requested, expected) in [
        ("shared-model", "route-b/shared-model"),
        (" SHARED-MODEL ", "route-b/shared-model"),
        ("route-b/shared-model", "route-b/shared-model"),
        ("vendor/model", "route-b/vendor/model"),
        ("gpt-5.6-sol", "gpt-5.6-sol"),
        ("unknown-model", "route-a/unknown-model"),
    ] {
        assert_eq!(
            route_subagent_model("route-a", requested, &targets, &config),
            expected,
            "requested: {requested}"
        );
    }

    let mut ambiguous = targets.clone();
    ambiguous.push(target("route-a", "shared-model", false));
    assert_eq!(
        route_subagent_model("route-a", "shared-model", &ambiguous, &config),
        "route-a/shared-model"
    );
    assert_eq!(
        route_subagent_model("route-a", "route-b/shared-model", &ambiguous, &config),
        "route-b/shared-model"
    );

    let official_targets = vec![target("openai", "gpt-5.6-sol", true)];
    for requested in ["gpt-5.6-sol", "openai/gpt-5.6-sol"] {
        assert_eq!(
            route_subagent_model("openai", requested, &official_targets, &config),
            "gpt-5.6-sol"
        );
    }
    assert_eq!(
        route_subagent_model("openai", "unknown-model", &official_targets, &config),
        "unknown-model"
    );
}

#[test]
fn native_subagent_runtime_models_use_upstream_model_ids() {
    let mut route = ProviderProfile::new("Relay");
    route.id = "route-a".to_string();
    route.short_name = "R".to_string();
    route.base_url = "https://relay.example/v1".to_string();
    route.api_key = "secret".to_string();
    route.normalize();
    let mut config = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        subagent_model: local_router::model_alias("route-a", "shared-model"),
        ..CodeyConfig::default()
    };
    config.selected_models_by_provider.insert(
        "route-a".to_string(),
        vec!["shared-model".to_string(), "worker-model".to_string()],
    );
    config.subagent_roles.get_mut("codey_worker").unwrap().model =
        local_router::model_alias("route-a", "worker-model");
    config
        .subagent_roles
        .get_mut("codey_explorer")
        .unwrap()
        .model = local_router::model_alias("route-a", "gpt-5.6-terra");
    config
        .subagent_roles
        .get_mut("codey_reviewer")
        .unwrap()
        .model = "custom/gpt-5.6-luna".to_string();
    let native = native_subagent_runtime_config(&config);

    assert_eq!(native.subagent_model, "shared-model");
    assert_eq!(native.subagent_roles["codey_worker"].model, "worker-model");
    assert_eq!(
        native.subagent_roles["codey_explorer"].model,
        "gpt-5.6-terra"
    );
    assert_eq!(
        native.subagent_roles["codey_reviewer"].model,
        "custom/gpt-5.6-luna"
    );
}

#[test]
fn native_subagent_runtime_strips_official_provider_prefix_without_route_targets() {
    let mut route = ProviderProfile::new("Custom");
    route.id = "custom".to_string();
    route.short_name = "C".to_string();
    route.base_url = "https://relay.example/v1".to_string();
    route.api_key = "secret".to_string();
    route.normalize();
    let mut config = CodeyConfig {
        active_profile_id: route.id.clone(),
        local_router_enabled: false,
        profiles: vec![route],
        subagent_model: "custom/gpt-5.6-sol".into(),
        subagent_roles: crate::config::uniform_subagent_roles("custom/gpt-5.6-sol", "high"),
        ..CodeyConfig::default()
    };
    config
        .subagent_roles
        .get_mut("codey_explorer")
        .unwrap()
        .model = "custom/gpt-5.6-terra".to_string();
    config.subagent_roles.get_mut("codey_worker").unwrap().model =
        "custom/gpt-5.6-luna".to_string();
    config
        .subagent_roles
        .get_mut("codey_reviewer")
        .unwrap()
        .model = "custom/vendor/model".to_string();
    let native = native_subagent_runtime_config(&config);

    assert_eq!(native.subagent_model, "gpt-5.6-sol");
    assert_eq!(
        native.subagent_roles["codey_explorer"].model,
        "gpt-5.6-terra"
    );
    assert_eq!(native.subagent_roles["codey_worker"].model, "gpt-5.6-luna");
    assert_eq!(
        native.subagent_roles["codey_reviewer"].model,
        "custom/vendor/model"
    );
}

#[test]
fn native_subagent_runtime_uses_synced_upstream_model_without_route_targets() {
    let mut route = ProviderProfile::new("Custom");
    route.id = "custom".to_string();
    route.base_url = "https://relay.example/v1".to_string();
    route.api_key = "secret".to_string();
    route.normalize();
    let mut config = CodeyConfig {
        active_profile_id: route.id.clone(),
        local_router_enabled: false,
        profiles: vec![route],
        subagent_model: "custom/vendor/model".into(),
        ..CodeyConfig::default()
    };
    config
        .upstream_models_by_provider
        .insert("custom".into(), vec!["vendor/model".into()]);

    let native = native_subagent_runtime_config(&config);

    assert_eq!(native.subagent_model, "vendor/model");
}

#[test]
fn native_subagent_runtime_recovers_deleted_route_aliases_when_catalog_read_fails() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[invalid").unwrap();
    let config = CodeyConfig {
        local_router_enabled: false,
        subagent_model: " Deleted/Vendor/Model ".into(),
        subagent_roles: crate::config::uniform_subagent_roles("Deleted/Vendor/Model", "high"),
        model_alias_history: std::collections::BTreeMap::from([
            ("deleted/vendor/model".into(), "Vendor/Model".into()),
            ("vendor/model".into(), "Model".into()),
        ]),
        ..CodeyConfig::default()
    };
    assert!(crate::commands::native_subagent_model_state(&config, home.path()).is_err());

    let native = reconciled_native_subagent_runtime_config(&config, home.path());

    assert_eq!(native.subagent_model, "Vendor/Model");
    assert!(
        native
            .subagent_roles
            .values()
            .all(|role| role.model == "Vendor/Model")
    );
    assert_eq!(config.subagent_model, " Deleted/Vendor/Model ");
}

#[test]
fn native_subagent_runtime_preserves_raw_ids_matching_provider_prefixes() {
    let mut route = ProviderProfile::new("Custom");
    route.id = "custom".into();
    route.base_url = "https://relay.example/v1".into();
    route.api_key = "secret".into();
    route.normalize();
    let config = CodeyConfig {
        local_router_enabled: false,
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        upstream_models_by_provider: std::collections::BTreeMap::from([
            ("custom".into(), vec!["Vendor/Model".into()]),
            ("native".into(), vec!["Custom/Vendor/Model".into()]),
        ]),
        model_alias_history: std::collections::BTreeMap::from([(
            "custom/vendor/model".into(),
            "Vendor/Model".into(),
        )]),
        subagent_model: " custom/vendor/model ".into(),
        subagent_roles: crate::config::uniform_subagent_roles("custom/vendor/model", "high"),
        ..CodeyConfig::default()
    };
    assert!(config.runtime_model_targets().is_empty());

    let native = native_subagent_runtime_config(&config);

    assert_eq!(native.subagent_model, "Custom/Vendor/Model");
    assert!(
        native
            .subagent_roles
            .values()
            .all(|role| role.model == "Custom/Vendor/Model")
    );
}

#[test]
fn native_subagent_runtime_preserves_expanded_raw_models_across_saved_restarts() {
    let home = tempfile::tempdir().unwrap();
    let store = crate::config::ConfigStore::new(home.path().join("codey.json"));
    std::fs::write(
        home.path().join("config.toml"),
        "model_provider = \"native\"\n[model_providers.native]\nname = \"Native\"\nbase_url = \"https://native.example/v1\"\nwire_api = \"responses\"\n",
    )
    .unwrap();
    let profiles = ["vendor", "native"]
        .map(|id| {
            let mut route = ProviderProfile::new(id);
            route.id = id.into();
            route.base_url = format!("https://{id}.example/v1");
            route.api_key = "secret".into();
            route.normalize();
            route
        })
        .to_vec();
    let mut config = CodeyConfig {
        local_router_enabled: false,
        active_profile_id: "native".into(),
        profiles,
        selected_models_by_provider: std::collections::BTreeMap::from([
            ("vendor".into(), vec!["Model".into()]),
            (
                "native".into(),
                vec!["fallback-model".into(), "Vendor/Model".into()],
            ),
        ]),
        model_alias_history: std::collections::BTreeMap::from([(
            "deleted/vendor/model".into(),
            "Vendor/Model".into(),
        )]),
        subagent_model: "native/Vendor/Model".into(),
        subagent_roles: crate::config::uniform_subagent_roles("native/Vendor/Model", "high"),
        ..CodeyConfig::default()
    };

    for requested in ["native/Vendor/Model", "Deleted/Vendor/Model"] {
        config.subagent_model = requested.into();
        config.subagent_roles = crate::config::uniform_subagent_roles(requested, "high");
        let native = reconciled_native_subagent_runtime_config(&config, home.path());

        assert_eq!(native.subagent_model, "Vendor/Model", "{requested}");
        assert!(
            native
                .subagent_roles
                .values()
                .all(|role| role.model == "Vendor/Model")
        );
        store.save(&native).unwrap();
        let saved = store.load().unwrap();
        let restarted = reconciled_native_subagent_runtime_config(&saved, home.path());
        assert_eq!(restarted.subagent_model, "Vendor/Model", "{requested}");
        assert!(
            restarted
                .subagent_roles
                .values()
                .all(|role| role.model == "Vendor/Model")
        );
    }
}

#[test]
fn native_subagent_runtime_follows_the_current_provider_models_and_efforts() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.toml"),
        r#"model_provider = "route-a"

[model_providers.route-a]
name = "Route A"
base_url = "https://route-a.example/v1"
wire_api = "responses"
experimental_bearer_token = "secret"
"#,
    )
    .unwrap();
    let mut route_a = ProviderProfile::new("Route A");
    route_a.id = "route-a".into();
    route_a.base_url = "https://route-a.example/v1".into();
    route_a.api_key = "secret".into();
    route_a.normalize();
    let mut route_b = ProviderProfile::new("Route B");
    route_b.id = "route-b".into();
    route_b.base_url = "https://route-b.example/v1".into();
    route_b.api_key = "secret".into();
    route_b.normalize();
    let config = CodeyConfig {
        local_router_enabled: false,
        active_profile_id: route_b.id.clone(),
        profiles: vec![route_a, route_b],
        selected_models_by_provider: std::collections::BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        upstream_models_by_provider: std::collections::BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        subagent_model: "route-b/model-b".into(),
        subagent_reasoning_effort: "max".into(),
        subagent_roles: crate::config::uniform_subagent_roles("route-b/model-b", "max"),
        ..CodeyConfig::default()
    };

    let native = reconciled_native_subagent_runtime_config(&config, home.path());

    assert_eq!(native.subagent_model, "model-a");
    assert_eq!(native.subagent_reasoning_effort, "low");
    assert!(
        native.subagent_roles.values().all(|selection| {
            selection.model == "model-a" && selection.reasoning_effort == "low"
        })
    );
}

#[test]
fn validate_router_provider_rejects_a_user_owned_router_before_maintenance() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        format!(
            "[model_providers.{ROUTER_PROVIDER_ID}]\n\
             name = \"User Router\"\n\
             base_url = \"https://example.com/v1\"\n"
        ),
    )
    .unwrap();

    let error = validate_router_provider(temp.path()).unwrap_err();
    assert!(error.to_string().contains("已占用 Codey 内部 Provider ID"));
}

#[test]
fn validate_router_provider_allows_a_codey_owned_resume_shim() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        format!(
            "model_provider = \"codey_global\"\n\
             \n\
             [model_providers.codey_global]\n\
             name = \"OpenAI\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             wire_api = \"responses\"\n\
             requires_openai_auth = true\n\
             \n\
             [model_providers.{ROUTER_PROVIDER_ID}]\n\
             name = \"Codey Local Router\"\n\
             base_url = \"https://chatgpt.com/backend-api/codex\"\n\
             wire_api = \"responses\"\n\
             requires_openai_auth = true\n\
             supports_websockets = false\n"
        ),
    )
    .unwrap();

    validate_router_provider(temp.path()).unwrap();
}

#[test]
fn validate_router_provider_reads_legacy_codey_global_after_resume_shim() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("config.toml"),
        "model_provider = \"codey_global\"\n\
         \n\
         [model_providers]\n\
         \n\
         [model_providers.codey_global]\n\
         name = \"OpenAI\"\n\
         base_url = \"https://chatgpt.com/backend-api/codex\"\n\
         wire_api = \"responses\"\n\
         requires_openai_auth = true\n",
    )
    .unwrap();

    assert!(crate::codex_config::prepare_persistent_router_resume_shim_at(temp.path()).unwrap());
    validate_router_provider(temp.path()).unwrap();
}

#[tokio::test]
async fn prepare_startup_storage_rejects_invalid_app_path() {
    let home = tempfile::tempdir().unwrap();
    let config = CodeyConfig {
        codex_app_path: home
            .path()
            .join("missing-installation")
            .display()
            .to_string(),
        ..CodeyConfig::default()
    };
    let mut timings = StartupStageTimings::default();
    let error = prepare_startup_storage(home.path(), &config, None, &mut timings)
        .await
        .err()
        .expect("invalid app path must fail");
    assert_eq!(error.to_string(), CODEX_APP_PATH_INVALID_ERROR);
}

#[tokio::test]
async fn startup_maintenance_preserves_router_and_other_provider_threads() {
    let temp = tempfile::tempdir().unwrap();
    let config = "model_provider = \"yescode\"\n\n[model_providers.yescode]\nbase_url = \"https://first.example/v1\"\n";
    std::fs::write(temp.path().join("config.toml"), config).unwrap();
    let database = rusqlite::Connection::open(temp.path().join("state_5.sqlite")).unwrap();
    database
        .execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, model_provider TEXT, model TEXT);",
        )
        .unwrap();
    let mut rollouts = Vec::new();
    for (index, provider) in [ROUTER_PROVIDER_ID, "aizz", "openai"].iter().enumerate() {
        let directory = temp.path().join(if index == 1 {
            "archived_sessions"
        } else {
            "sessions"
        });
        std::fs::create_dir_all(&directory).unwrap();
        let thread_id = format!("thread-{index}");
        let model = "route-aizz/gpt-5.6-luna";
        let rollout = directory.join(format!("rollout-{thread_id}.jsonl"));
        let content = format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": thread_id, "model_provider": provider, "model": model }
            })
        );
        std::fs::write(&rollout, &content).unwrap();
        database
            .execute(
                "INSERT INTO threads VALUES (?1, ?2, ?3)",
                rusqlite::params![thread_id, provider, model],
            )
            .unwrap();
        rollouts.push((rollout, content));
    }

    validate_router_provider(temp.path()).unwrap();
    let summary = run_startup_session_maintenance(temp.path()).await.unwrap();

    assert_eq!(summary.status, "ready");
    assert_eq!(summary.files_fixed, 0);
    assert_eq!(summary.sqlite_rows_updated, 0);
    assert_eq!(
        std::fs::read_to_string(temp.path().join("config.toml")).unwrap(),
        config
    );
    for (path, original) in rollouts {
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }
    let rows = database
        .prepare("SELECT model_provider, model FROM threads ORDER BY id")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        rows,
        [ROUTER_PROVIDER_ID, "aizz", "openai"]
            .map(|provider| { (provider.to_string(), "route-aizz/gpt-5.6-luna".to_string()) })
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_launch_forces_a_new_app_instance() {
    let command = build_fresh_macos_open_command(
        std::path::Path::new("/Applications/ChatGPT.app"),
        9229,
        &["--force-renderer-accessibility".to_string()],
    );
    assert_eq!(command.first().map(String::as_str), Some("open"));
    assert!(command.iter().any(|part| part == "-n"));
    assert!(command.iter().any(|part| part == "-W"));
    assert!(
        command
            .iter()
            .any(|part| part == "--remote-debugging-port=9229")
    );
    assert!(
        command
            .iter()
            .any(|part| part == "--force-renderer-accessibility")
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_running_check_does_not_match_an_unrelated_app_path() {
    let temp = tempfile::tempdir().unwrap();
    let running = stop_running_macos_codex(&temp.path().join("Missing.app"))
        .await
        .unwrap();
    assert!(!running);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_running_check_matches_only_the_app_main_executable() {
    let processes = crate::process_tree::parse_unix_process_snapshot(
        b"100 1 100 Thu Jul 23 19:23:12 2026 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT --remote-debugging-port=9229\n\
          101 100 100 Thu Jul 23 19:23:13 2026 /Applications/ChatGPT.app/Contents/Resources/codex app-server\n\
          102 101 102 Thu Jul 23 19:23:14 2026 /Applications/ChatGPT.app/Contents/Frameworks/Chromium Helper\n",
    );
    assert!(macos_main_executable_is_running(
        &processes,
        Path::new("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT"),
    ));
    assert!(!macos_main_executable_is_running(
        &processes[1..],
        Path::new("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT"),
    ));
}

#[test]
fn prelaunch_cleanup_includes_bundle_helpers_and_external_descendants() {
    let processes = crate::process_tree::parse_unix_process_snapshot(
        b"100 1 100 Thu Jul 23 19:23:12 2026 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT --inspect\n\
          101 100 100 Thu Jul 23 19:23:13 2026 /Applications/ChatGPT.app/Contents/Resources/codex app-server\n\
          102 101 102 Thu Jul 23 19:23:14 2026 node ./mcp/server.mjs\n\
          103 1 103 Thu Jul 23 19:23:15 2026 /Applications/ChatGPT.app/Contents/Frameworks/browser_crashpad_handler\n\
          200 1 200 Thu Jul 23 19:23:16 2026 unrelated\n",
    );
    assert_eq!(
        installed_codex_process_ids(&processes, Path::new("/Applications/ChatGPT.app")),
        HashSet::from([100, 101, 102, 103])
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_cleanup_tracks_the_launched_tree_across_open_exit_and_pid_reuse() {
    let mut launch = UnixCodexProcesses::for_child(Some(90));
    let executable = Path::new("/Applications/ChatGPT.app/Contents/MacOS/ChatGPT");
    let mut initial = crate::process_tree::parse_unix_process_snapshot(
        b"90 80 90 Thu Jul 23 19:23:12 2026 open -n -W -a /Applications/ChatGPT.app\n\
          100 1 100 Thu Jul 23 19:23:12 2026 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT --remote-debugging-port=9229\n\
          101 100 100 Thu Jul 23 19:23:13 2026 /Applications/ChatGPT.app/Contents/Resources/codex app-server\n\
          102 101 102 Thu Jul 23 19:23:14 2026 node ./mcp/server.mjs\n\
          103 100 103 Thu Jul 23 19:23:15 2026 /Applications/ChatGPT.app/Contents/Frameworks/browser_crashpad_handler\n\
          200 1 200 Thu Jul 23 19:23:16 2026 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT --remote-debugging-port=92290\n\
          300 1 300 Thu Jul 23 19:23:16 2026 /other/app --remote-debugging-port=9229\n",
    );
    initial[0].parent_process_id = std::process::id();
    assert!(launch.capture_app(&initial, executable, "--remote-debugging-port=9229"));
    let mut running = initial.clone();
    running.extend(crate::process_tree::parse_unix_process_snapshot(
        b"104 101 104 Thu Jul 23 19:24:01 2026 node ./another-server.mjs\n",
    ));
    assert_eq!(
        launch.owned_ids(&running),
        HashSet::from([90, 100, 101, 102, 103, 104])
    );

    let orphaned = crate::process_tree::parse_unix_process_snapshot(
        b"105 1 100 Thu Jul 23 19:24:01 2026 /Applications/ChatGPT.app/Contents/Resources/codex app-server\n\
          201 1 201 Thu Jul 23 20:23:12 2026 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT\n",
    );
    assert_eq!(launch.owned_ids(&orphaned), HashSet::from([105]));

    // open 与主程序的进程号都已复用，独立运行的旧助手仍保留原身份。
    let after_exit = crate::process_tree::parse_unix_process_snapshot(
        b"90 1 90 Thu Jul 23 20:23:12 2026 unrelated\n\
          100 1 100 Thu Jul 23 20:23:12 2026 /Applications/ChatGPT.app/Contents/MacOS/ChatGPT --remote-debugging-port=9229\n\
          110 100 100 Thu Jul 23 20:23:12 2026 /Applications/ChatGPT.app/Contents/Resources/codex app-server\n\
          103 1 103 Thu Jul 23 19:23:15 2026 /Applications/ChatGPT.app/Contents/Frameworks/browser_crashpad_handler\n",
    );
    assert_eq!(launch.owned_ids(&after_exit), HashSet::from([103]));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_cleanup_spares_the_app_started_after_the_first_snapshot() {
    let temp = tempfile::tempdir().unwrap();
    let executable = temp.path().join("ChatGPT");
    std::os::unix::fs::symlink("/bin/sh", &executable).unwrap();
    let marker = format!("--remote-debugging-port={}", std::process::id());
    let spawn_app = || {
        Command::new(&executable)
            .args(["-c", "read -r line", &marker])
            .stdin(std::process::Stdio::piped())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let mut original = spawn_app();
    let mut launch = UnixCodexProcesses::for_child(None);
    let processes = crate::process_tree::unix_process_snapshot().await.unwrap();
    assert!(launch.capture_app(&processes, &executable, &marker));
    assert_eq!(
        launch.owned_ids(&processes),
        HashSet::from([original.id().unwrap()])
    );
    let mut updated = spawn_app();
    launch.stop_from_snapshot(processes).await.unwrap();
    assert!(
        original.try_wait().unwrap().is_some(),
        "旧版 Codex 仍在运行"
    );
    assert!(
        updated.try_wait().unwrap().is_none(),
        "轮询期间误关了新版 Codex"
    );
    updated.kill().await.unwrap();
}

#[tokio::test]
async fn unix_shutdown_spares_a_relaunched_app_at_the_same_path() {
    let temp = tempfile::tempdir().unwrap();
    let app = temp.path().join("ChatGPT.app");
    let executable = app.join("Contents/MacOS/ChatGPT");
    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    // 部分 Linux 发行版的 sleep 会拒绝以 ChatGPT 为程序名启动。
    std::os::unix::fs::symlink("/bin/sh", &executable).unwrap();
    let mut previous = Command::new(&executable)
        .args(["-c", "exit 0"])
        .process_group(0)
        .spawn()
        .unwrap();
    let previous_id = previous.id();
    assert!(previous.wait().await.unwrap().success());

    let mut updated = Command::new(&executable)
        .args(["-c", "read -r line"])
        .stdin(std::process::Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    UnixCodexProcesses::for_child(previous_id)
        .stop()
        .await
        .unwrap();
    assert!(updated.try_wait().unwrap().is_none(), "新版 Codex 被误关");
    updated.kill().await.unwrap();
}

#[tokio::test]
async fn unix_shutdown_terminates_the_spawned_process_group() {
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 30 & wait"]);
    command.process_group(0);
    let mut child = command.spawn().expect("spawn process tree");
    let process_id = child.id().expect("child process id");

    UnixCodexProcesses::for_child(Some(process_id))
        .stop()
        .await
        .expect("terminate process tree");

    tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .expect("root process was left running")
        .expect("wait for root process");
}

#[tokio::test]
async fn exit_watcher_reports_a_naturally_exited_child() {
    for code in [0, 23] {
        let child = Command::new("sh")
            .args(["-c", &format!("exit {code}")])
            .spawn()
            .expect("spawn short-lived child");
        let child = Arc::new(Mutex::new(Some(child)));
        let exited = Arc::new(AtomicBool::new(false));
        let (_shutdown, exit_rx, task) = spawn_codex_exit_watcher(child, exited.clone());

        let exit = tokio::time::timeout(Duration::from_secs(2), exit_rx)
            .await
            .expect("watcher timed out")
            .expect("watcher was cancelled");
        task.await.expect("watcher task failed");
        assert!(exited.load(Ordering::Acquire));
        assert_eq!(exit.exit_code, Some(code));
        assert_eq!(exit.platform, std::env::consts::OS);
    }
}

#[tokio::test]
async fn startup_patch_cleanup_retains_process_identity_until_stop_succeeds() {
    let child = Command::new("sleep")
        .arg("30")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let process_id = child.id();
    let mut spawned = SpawnedCodex {
        child: Some(child),
        process_id,
        unix_processes: UnixCodexProcesses::for_child(process_id),
        performance_status: String::new(),
        performance_detail: String::new(),
        startup_injection_mode: String::new(),
    };
    for _ in 0..2 {
        assert!(
            complete_spawned_codex_cleanup(&mut spawned, Err(anyhow::anyhow!("stop failed")))
                .await
                .is_err()
        );
        assert_eq!(spawned.process_id, process_id);
        let child = spawned.child.as_mut().unwrap();
        assert_eq!(child.id(), process_id);
        assert!(child.try_wait().unwrap().is_none());
    }
    spawned.child.as_mut().unwrap().kill().await.unwrap();
    complete_spawned_codex_cleanup(&mut spawned, Ok(()))
        .await
        .unwrap();
    assert!(spawned.child.is_none());
    assert!(spawned.process_id.is_none());
}

#[tokio::test]
async fn failed_renderer_injection_retains_cleanup_until_process_tree_stop_succeeds() {
    for final_reap in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let config_path = temp.path().join("config.toml");
        std::fs::write(&config_path, "runtime config").unwrap();
        let router = LocalRouter::start(&CodeyConfig::default()).await.unwrap();
        let router_endpoint = router.endpoint();
        let router_health_url = format!(
            "{}/codey/concurrency",
            router_endpoint.base_url.trim_end_matches("/v1")
        );
        let child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let process_id = child.id();
        let cleanup = Arc::new(PendingRuntimeCleanup {
            home: temp.path().to_path_buf(),
            app_dir: temp.path().join("missing-codex-app"),
            process_id,
            unix_processes: UnixCodexProcesses::for_child(process_id),
            child: Arc::new(Mutex::new(Some(child))),
            local_router_enabled: true,
            local_router: Mutex::new(None),
        });
        let restore = || async {
            std::fs::write(&config_path, "restored config").map_err(anyhow::Error::from)
        };
        // 使用注入失败分支的同一清理动作，首次失败不能回收 Child 或恢复配置。
        let error = cleanup_initial_renderer_failure(
            Arc::clone(&cleanup),
            recovery::recoverable("renderer injection failed"),
            async { anyhow::bail!("process snapshot unavailable") },
            restore(),
        )
        .await
        .context("startup context");
        // 启动握手失败会先经过此层，仍须保留类型化的清理责任。
        let error = restore_runtime_config_after_error(temp.path(), true, error).await;
        assert!(PendingRuntimeCleanup::from_error(&error).is_some());
        let error =
            finish_failed_runtime_start(error, Some(router), temp.path(), &cleanup.app_dir, true)
                .await;
        assert!(!error.is::<recovery::IntegrationFailure>());
        // 原生回退不得吞掉携带进程身份的错误。
        let error =
            recovery::after_integration_failure(temp.path(), &cleanup.app_dir, true, error).await;
        let state = Arc::new(crate::commands::AppState::default());
        *state.failed_runtime_start.lock().await = PendingRuntimeCleanup::from_error(&error);
        drop(error);
        assert!(state.runtime.lock().await.is_none());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for _ in 0..2 {
            let retained = state.failed_runtime_start.lock().await.clone().unwrap();
            assert!(Arc::ptr_eq(&retained, &cleanup));
            assert_eq!(retained.process_id, process_id);
            assert_eq!(retained.unix_processes.process_group_id, process_id);
            assert_eq!(
                retained.child.lock().await.as_ref().unwrap().id(),
                process_id
            );
            assert_eq!(
                std::fs::read_to_string(&config_path).unwrap(),
                "runtime config"
            );
            assert_eq!(
                client
                    .get(&router_health_url)
                    .header(
                        crate::local_router::ROUTER_AUTH_HEADER,
                        &router_endpoint.token
                    )
                    .send()
                    .await
                    .unwrap()
                    .status(),
                reqwest::StatusCode::OK
            );
            // 生产 stop 的保留与重试分支继续使用同一清理对象。
            let failed =
                crate::commands::cleanup_pending_runtime_start_with(&state, |pending| async move {
                    pending
                        .stop_with_cleanup(async { anyhow::bail!("still unavailable") }, restore())
                        .await
                })
                .await;
            assert!(failed.is_err());
        }
        if final_reap {
            crate::commands::reap_runtime_child_before_exit(&state)
                .await
                .unwrap();
            assert!(cleanup.child.lock().await.is_none());
            assert!(state.failed_runtime_start.lock().await.is_some());
            assert_eq!(
                std::fs::read_to_string(&config_path).unwrap(),
                "runtime config"
            );
            assert_eq!(
                client
                    .get(&router_health_url)
                    .header(
                        crate::local_router::ROUTER_AUTH_HEADER,
                        &router_endpoint.token
                    )
                    .send()
                    .await
                    .unwrap()
                    .status(),
                reqwest::StatusCode::OK
            );
        }
        let cleaned =
            crate::commands::cleanup_pending_runtime_start_with(&state, |pending| async move {
                pending
                    .stop_with_cleanup(pending.stop_processes(), restore())
                    .await
            })
            .await
            .unwrap();
        assert!(cleaned);
        assert!(state.failed_runtime_start.lock().await.is_none());
        assert!(cleanup.child.lock().await.is_none());
        assert!(cleanup.local_router.lock().await.is_none());
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            "restored config"
        );
        assert!(
            client
                .get(&router_health_url)
                .header(
                    crate::local_router::ROUTER_AUTH_HEADER,
                    &router_endpoint.token
                )
                .send()
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn completed_renderer_failure_cleanup_preserves_native_fallback_cause() {
    let temp = tempfile::tempdir().unwrap();
    let cleanup = Arc::new(PendingRuntimeCleanup {
        home: temp.path().to_path_buf(),
        app_dir: temp.path().join("missing-codex-app"),
        process_id: None,
        unix_processes: UnixCodexProcesses::default(),
        child: Arc::new(Mutex::new(None)),
        local_router_enabled: false,
        local_router: Mutex::new(None),
    });
    let restored = AtomicBool::new(false);
    let error = cleanup_initial_renderer_failure(
        cleanup,
        recovery::recoverable("renderer injection failed"),
        async { Ok(()) },
        async {
            restored.store(true, Ordering::SeqCst);
            Ok(())
        },
    )
    .await;
    assert!(restored.load(Ordering::SeqCst));
    assert!(error.is::<recovery::IntegrationFailure>());
    assert!(PendingRuntimeCleanup::from_error(&error).is_none());
}

#[tokio::test]
async fn runtime_stop_preserves_resources_on_failure_and_allows_retry() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("config.toml");
    std::fs::write(&config_path, "runtime config").unwrap();
    let config = CodeyConfig::default();
    let router = LocalRouter::start(&config).await.unwrap();
    let router_endpoint = router.endpoint();
    let router_health_url = format!(
        "{}/codey/concurrency",
        router_endpoint.base_url.trim_end_matches("/v1")
    );
    let child = Command::new("sleep")
        .arg("30")
        .kill_on_drop(true)
        .process_group(0)
        .spawn()
        .unwrap();
    let process_id = child.id();
    let child = Arc::new(Mutex::new(Some(child)));
    let (exit_shutdown, exit_rx, exit_task) =
        spawn_codex_exit_watcher(child.clone(), Arc::new(AtomicBool::new(false)));
    let (watchdog_shutdown, watchdog_rx) = oneshot::channel();
    let watchdog_task = tokio::spawn(async move {
        let _ = watchdog_rx.await;
    });
    let runtime = CodeyRuntime {
        codex_app_path: temp.path().join("nonexistent-codex-app"),
        maintenance: MaintenanceStatus {
            session_status: String::new(),
            session_files_fixed: 0,
            sqlite_rows_updated: 0,
            ghost_tasks_pruned: 0,
            performance_status: String::new(),
            performance_detail: String::new(),
            startup_injection_mode: String::new(),
        },
        context_budgets: Default::default(),
        global_context_budget: Default::default(),
        context_budget_lease_active: false,
        startup_used_codey_catalog: false,
        has_active_model_catalog: AtomicBool::new(false),
        active_model_catalog_pointer: Mutex::new(Default::default()),
        runtime_catalog_sync_enabled: false,
        runtime_catalog_test_paths: None,
        context_budget_restart_required: AtomicBool::new(false),
        applied_model_config: RwLock::new(AppliedModelConfig::new(config.clone())),
        applied_subagent_config: RwLock::new(std::sync::Arc::new(
            RuntimeSubagentConfig::from_config(&config),
        )),
        subagent_route_catalog_installed: false,
        subagent_restart_config: RwLock::new(None),
        olem_active: config.olem_enabled,
        olem_startup_error: None,
        applied_config: config,
        injection_statuses: Arc::new(RwLock::new(Arc::from([]))),
        injection_scripts: cdp::prepare_injection_scripts(false, false, false, &[]),
        injection_websocket_url: Arc::new(RwLock::new(Arc::from(""))),
        child,
        process_id,
        unix_processes: UnixCodexProcesses::for_child(process_id),
        watchdog_shutdown: Mutex::new(Some(watchdog_shutdown)),
        watchdog_task: Mutex::new(Some(watchdog_task)),
        exit_watchdog_shutdown: Mutex::new(Some(exit_shutdown)),
        exit_watchdog_task: Mutex::new(Some(exit_task)),
        session_official_account_id: Mutex::new(None),
        local_router: Some(router),
    };
    let restore = || async { std::fs::write(&config_path, "restored config").map_err(Into::into) };
    let failure = runtime
        .stop_with_cleanup(
            async {
                Command::new(temp.path().join("missing-process-stopper"))
                    .status()
                    .await
                    .context("process stop failed")?;
                Ok(())
            },
            restore(),
        )
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("清理 Codex 遗留进程失败"));
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "runtime config"
    );
    assert!(
        !runtime
            .watchdog_task
            .lock()
            .await
            .as_ref()
            .unwrap()
            .is_finished()
    );
    assert!(
        !runtime
            .exit_watchdog_task
            .lock()
            .await
            .as_ref()
            .unwrap()
            .is_finished()
    );
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    assert_eq!(
        client
            .get(&router_health_url)
            .header(
                crate::local_router::ROUTER_AUTH_HEADER,
                &router_endpoint.token
            )
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );

    // 最终退出的精确回收必须从 watcher 取回 Child，不能终止无关进程，
    // 也不能将局部回收视为整个进程树清理成功而恢复配置或关闭路由。
    let mut unrelated_child = Command::new("sleep")
        .arg("30")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    runtime.reap_owned_child_before_exit().await.unwrap();
    runtime.reap_owned_child_before_exit().await.unwrap();
    assert!(runtime.child.lock().await.is_none());
    assert!(unrelated_child.try_wait().unwrap().is_none());
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "runtime config"
    );
    assert_eq!(
        client
            .get(&router_health_url)
            .header(
                crate::local_router::ROUTER_AUTH_HEADER,
                &router_endpoint.token
            )
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    unrelated_child.kill().await.unwrap();

    // 配置恢复失败后仍保留路由，后续完整清理成功才将它关闭。
    let failure = runtime
        .stop_with_cleanup(runtime.unix_processes.stop(), async {
            std::fs::write(config_path.join("invalid-child"), "config").map_err(Into::into)
        })
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("恢复 Codex 配置失败"));
    let _ = tokio::time::timeout(Duration::from_secs(1), exit_rx)
        .await
        .unwrap();
    assert!(runtime.child.lock().await.is_none());
    assert_eq!(
        client
            .get(&router_health_url)
            .header(
                crate::local_router::ROUTER_AUTH_HEADER,
                &router_endpoint.token
            )
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::OK
    );
    runtime
        .stop_with_cleanup(async { Ok(()) }, restore())
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&config_path).unwrap(),
        "restored config"
    );
    assert!(
        client
            .get(&router_health_url)
            .header(
                crate::local_router::ROUTER_AUTH_HEADER,
                &router_endpoint.token
            )
            .send()
            .await
            .is_err()
    );
}

#[tokio::test]
async fn exit_watcher_returns_the_child_to_stop_on_shutdown() {
    let child = Command::new("sh")
        .args(["-c", "sleep 30"])
        .spawn()
        .expect("spawn long-lived child");
    let child = Arc::new(Mutex::new(Some(child)));
    let exited = Arc::new(AtomicBool::new(false));
    let (shutdown, _exit_rx, task) = spawn_codex_exit_watcher(child.clone(), exited.clone());

    shutdown.send(()).expect("send watcher shutdown");
    task.await.expect("watcher task failed");

    assert!(!exited.load(Ordering::Acquire));
    let mut process = child
        .lock()
        .await
        .take()
        .expect("watcher should return the child");
    process.kill().await.expect("kill child");
    process.wait().await.expect("reap child");
}

#[test]
fn cdp_watchdog_requires_consecutive_failures_before_reinjecting() {
    let mut counters = InjectionFailureCounters::default();

    assert!(!watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unhealthy
    ));
    assert_eq!(counters.unhealthy, 1);
    assert!(!watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Healthy
    ));
    assert_eq!(counters, InjectionFailureCounters::default());
    assert!(!watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unhealthy
    ));
    assert!(watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unhealthy
    ));
}

#[test]
fn cdp_watchdog_waits_out_renderer_timeouts_but_not_forever() {
    let mut counters = InjectionFailureCounters::default();

    for _ in 1..CDP_WATCHDOG_INCONCLUSIVE_LIMIT {
        assert!(!watchdog_should_reinject(
            &mut counters,
            InjectionHealth::Inconclusive
        ));
    }
    // A busy renderer is left alone for a while, but a bridge that never
    // round-trips again must still be rebuilt.
    assert!(watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Inconclusive
    ));
}

#[test]
fn cdp_watchdog_rebuilds_an_unresponsive_page_endpoint_sooner_than_a_busy_one() {
    let mut counters = InjectionFailureCounters::default();

    for _ in 1..CDP_WATCHDOG_UNRESPONSIVE_THRESHOLD {
        assert!(!watchdog_should_reinject(
            &mut counters,
            InjectionHealth::Unresponsive
        ));
    }
    assert!(watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unresponsive
    ));
}

#[test]
fn cdp_watchdog_alternating_failures_cannot_reset_each_others_budget() {
    let mut counters = InjectionFailureCounters::default();

    // A half-dead bridge that alternates shapes must still reach reinjection;
    // sharing one counter let each shape erase the other's progress.
    assert!(!watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unhealthy
    ));
    assert!(!watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Inconclusive
    ));
    assert!(!watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unresponsive
    ));
    assert!(watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unhealthy
    ));
}

#[test]
fn cdp_watchdog_reinjects_as_soon_as_the_bridge_pump_finishes() {
    let mut counters = InjectionFailureCounters::default();

    // The pump already reported that the page can no longer reach the backend;
    // waiting for the next probe verdict would only delay the rebuild.
    assert!(watchdog_should_reinject(
        &mut counters,
        InjectionHealth::BridgeClosed
    ));
    assert_eq!(counters, InjectionFailureCounters::default());
}

#[test]
fn failed_reinjection_keeps_every_budget_one_step_below_its_threshold() {
    let mut counters = InjectionFailureCounters::after_failed_reinjection();

    assert_eq!(counters.unhealthy, CDP_WATCHDOG_FAILURE_THRESHOLD - 1);
    assert_eq!(
        counters.unresponsive,
        CDP_WATCHDOG_UNRESPONSIVE_THRESHOLD - 1
    );
    assert_eq!(counters.inconclusive, CDP_WATCHDOG_INCONCLUSIVE_LIMIT - 1);
    // The next matching failure retries immediately, keeping the watchdog at
    // most one rebuild attempt per interval.
    assert!(watchdog_should_reinject(
        &mut counters,
        InjectionHealth::Unhealthy
    ));
}

#[test]
fn cdp_watchdog_immediately_rediscovers_an_unavailable_target() {
    let mut counters = InjectionFailureCounters {
        unhealthy: 1,
        inconclusive: 3,
        unresponsive: 1,
    };

    assert!(watchdog_should_reinject(
        &mut counters,
        InjectionHealth::TargetUnavailable
    ));
    assert_eq!(counters, InjectionFailureCounters::default());
}
