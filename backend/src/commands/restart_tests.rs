use std::collections::BTreeMap;

use super::*;

#[test]
fn api_key_launch_rejects_new_or_active_official_account_routes() {
    let mut api_route = crate::config::ProviderProfile::new("Relay");
    api_route.id = "relay".into();
    api_route.base_url = "https://relay.example/v1".into();
    api_route.api_key = "secret".into();
    api_route.normalize();
    let previous = CodeyConfig {
        active_profile_id: api_route.id.clone(),
        profiles: vec![api_route.clone()],
        official_account_available_this_launch: false,
        ..CodeyConfig::default()
    };

    let mut official = crate::config::ProviderProfile::new("Official");
    official.id = "official".into();
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();

    let mut with_new_official = previous.clone();
    with_new_official.profiles.push(official.clone());
    assert!(
        validate_official_account_config_change(&previous, &with_new_official)
            .unwrap_err()
            .contains("不能新增")
    );

    let previous_with_saved_official = CodeyConfig {
        profiles: vec![api_route, official.clone()],
        ..previous
    };
    let mut activated = previous_with_saved_official.clone();
    activated.active_profile_id = official.id;
    assert!(
        validate_official_account_config_change(&previous_with_saved_official, &activated)
            .unwrap_err()
            .contains("不能启用")
    );

    let mut disabled = activated;
    disabled.profiles[1].enabled = false;
    assert!(
        validate_official_account_config_change(&previous_with_saved_official, &disabled).is_ok()
    );
}

#[test]
fn api_key_launch_allows_stored_account_routes() {
    let mut api_route = crate::config::ProviderProfile::new("Relay");
    api_route.id = "relay".into();
    api_route.base_url = "https://relay.example/v1".into();
    api_route.api_key = "secret".into();
    api_route.normalize();
    let previous = CodeyConfig {
        active_profile_id: api_route.id.clone(),
        profiles: vec![api_route.clone()],
        official_account_available_this_launch: false,
        ..CodeyConfig::default()
    };

    let mut stored = crate::config::ProviderProfile::new("主力账号");
    stored.id = crate::config::official_profile_id("acct-one");
    stored.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    stored.official_account_id = Some("acct-one".into());
    stored.normalize();

    // 存储账号自带凭据，本地路由可以直接使用，因此 API Key 启动时也允许
    // 出现并启用这类线路。
    let mut with_stored = previous.clone();
    with_stored.profiles.push(stored.clone());
    assert!(validate_official_account_config_change(&previous, &with_stored).is_ok());

    let mut activated = with_stored.clone();
    activated.active_profile_id = stored.id.clone();
    assert!(validate_official_account_config_change(&with_stored, &activated).is_ok());

    // 本地路由关闭后存储账号的凭据没有出口，仍然按原来的限制处理。
    let mut router_disabled = with_stored;
    router_disabled.local_router_enabled = false;
    assert!(
        validate_official_account_config_change(&previous, &router_disabled)
            .unwrap_err()
            .contains("不能新增")
    );
}

#[test]
fn official_account_launch_allows_official_routes() {
    let previous = CodeyConfig {
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    };
    let mut official = crate::config::ProviderProfile::new("Official");
    official.id = "official".into();
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let mut next = previous.clone();
    next.active_profile_id = official.id.clone();
    next.profiles.push(official);

    assert!(validate_official_account_config_change(&previous, &next).is_ok());
}

#[test]
fn unknown_official_auth_from_auto_store_allows_official_only_launch_to_reach_runtime() {
    let mut official = crate::config::ProviderProfile::new("OpenAI 官方直登");
    official.id = crate::config::DERIVED_OFFICIAL_PROFILE_ID.into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let previous = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official.clone()],
        initial_route_import_completed: true,
        ..CodeyConfig::default()
    }
    .normalize();

    let next = route_config_for_official_probe(
        &previous,
        crate::codex_provider::OfficialAccountLaunch {
            status: crate::codex_provider::OfficialAccountProfileStatus::Unknown {
                profile: official.clone(),
                reason: concat!(
                    "无法运行 codex login status：拒绝访问。 (os error 5)；",
                    "Codex auth.json 未包含 ChatGPT token（authMode=missing, ",
                    "chatgptTokenFields=[\"access_token\", \"id_token\", \"refresh_token\"], ",
                    "openaiApiKeyPresent=false），当前凭据存储为 auto，",
                    "可能由系统凭据存储接管"
                )
                .into(),
            },
            profiles: vec![official.clone()],
            has_stored_accounts: false,
        },
    )
    .unwrap();

    assert!(next.official_account_available_this_launch);
    assert_eq!(
        next.official_account_status_this_launch,
        crate::config::LaunchOfficialAccountStatus::Unknown
    );
    assert!(next.router_requires_openai_auth());
    assert!(next.profiles.iter().any(|profile| profile.official_account));
}

#[test]
fn unknown_official_auth_does_not_force_openai_auth_for_third_party_launches() {
    let mut relay = crate::config::ProviderProfile::new("Relay");
    relay.id = "relay".into();
    relay.base_url = "https://relay.example/v1".into();
    relay.api_key = "secret".into();
    relay.normalize();
    let mut official = crate::config::ProviderProfile::new("OpenAI 官方直登");
    official.id = crate::config::DERIVED_OFFICIAL_PROFILE_ID.into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let previous = CodeyConfig {
        active_profile_id: relay.id.clone(),
        profiles: vec![official.clone(), relay.clone()],
        default_model: crate::local_router::model_alias("relay", "gpt-5.6-sol"),
        selected_models_by_provider: std::collections::BTreeMap::from([(
            "relay".into(),
            vec!["gpt-5.6-sol".into()],
        )]),
        initial_route_import_completed: true,
        ..CodeyConfig::default()
    }
    .normalize();

    let next = route_config_for_official_probe(
        &previous,
        crate::codex_provider::OfficialAccountLaunch {
            status: crate::codex_provider::OfficialAccountProfileStatus::Unknown {
                profile: official.clone(),
                reason: "auth.json not found under auto store".into(),
            },
            profiles: vec![official.clone()],
            has_stored_accounts: false,
        },
    )
    .unwrap();

    assert!(!next.official_account_available_this_launch);
    assert_eq!(
        next.official_account_status_this_launch,
        crate::config::LaunchOfficialAccountStatus::Unknown
    );
    assert!(!next.router_requires_openai_auth());
    assert_eq!(next.profiles, previous.profiles);
    assert_eq!(next.active_profile_id, "relay");
}

#[test]
fn unavailable_official_auth_error_keeps_safe_probe_diagnostics() {
    let mut official = crate::config::ProviderProfile::new("OpenAI 官方直登");
    official.id = crate::config::DERIVED_OFFICIAL_PROFILE_ID.into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();
    let previous = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        initial_route_import_completed: true,
        ..CodeyConfig::default()
    }
    .normalize();

    let error = route_config_for_official_probe(
        &previous,
        crate::codex_provider::OfficialAccountLaunch {
            status: crate::codex_provider::OfficialAccountProfileStatus::Unavailable {
                reason:
                    "nativeStatus=not_logged_in; executable=codex.exe; credentialsIncluded=false"
                        .into(),
            },
            profiles: Vec::new(),
            has_stored_accounts: false,
        },
    )
    .unwrap_err();

    assert!(error.contains("没有设为默认的官方账号"));
    assert!(error.contains("nativeStatus=not_logged_in"));
    assert!(error.contains("executable=codex.exe"));
    assert!(error.contains("credentialsIncluded=false"));
}

#[test]
fn full_config_save_restores_route_secrets_and_source_owned_identity() {
    let mut saved = crate::config::ProviderProfile::new("Imported Relay");
    saved.id = "route-profile".into();
    saved.base_url = "https://relay.example/v1".into();
    saved.api_key = "saved-secret".into();
    saved.api_key_configured = true;
    saved.source_provider_id = Some("source-provider".into());
    saved.supports_remote_compaction = true;
    saved
        .model_request_headers
        .insert("X-Private-Route".into(), "private-header".into());
    let previous = CodeyConfig {
        active_profile_id: saved.id.clone(),
        profiles: vec![saved.clone()],
        ..CodeyConfig::default()
    };

    let mut redacted = saved;
    redacted.api_key.clear();
    redacted.api_key_configured = true;
    redacted.source_provider_id = Some("spoofed-provider".into());
    redacted.supports_remote_compaction = false;
    redacted
        .model_request_headers
        .insert("X-Private-Route".into(), "edited-header".into());

    let merged = merge_profile_secrets(vec![redacted], &previous).unwrap();

    assert_eq!(merged[0].api_key, "saved-secret");
    assert_eq!(merged[0].provider_id(), "source-provider");
    assert!(!merged[0].supports_remote_compaction);
    assert_eq!(
        merged[0]
            .model_request_headers
            .get("X-Private-Route")
            .map(String::as_str),
        Some("edited-header")
    );
}

#[test]
fn full_config_save_requires_short_names_and_preserves_blank_long_names() {
    let mut saved = crate::config::ProviderProfile::new("主线路");
    saved.id = "route-profile".into();
    saved.short_name = "主".into();
    saved.base_url = "https://relay.example/v1".into();
    saved.api_key = "saved-secret".into();
    let previous = CodeyConfig {
        active_profile_id: saved.id.clone(),
        profiles: vec![saved.clone()],
        ..CodeyConfig::default()
    }
    .normalize();
    let mut draft = saved;
    draft.name.clear();
    let merged = merge_profile_secrets(vec![draft.clone()], &previous).unwrap();
    assert_eq!(merged[0].name, "");
    assert_eq!(merged[0].short_name, "主");
    assert_eq!(merged[0].provider_id(), "route-profile");
    draft.short_name = " ".into();
    assert_eq!(
        merge_profile_secrets(vec![draft], &previous).unwrap_err(),
        "请输入短名称"
    );
}

#[test]
fn every_available_route_model_can_be_selected_for_subagents() {
    let state = model_catalog::ModelSelectionState {
        third_party_models: vec!["provider-coder".into()],
        official_models: vec![model_catalog::OfficialModelAvailability {
            slug: "gpt-5.6-luna".into(),
            display_name: "GPT-5.6-Luna".into(),
            supported: true,
            supported_reasoning_efforts: vec!["low".into(), "high".into()],
            default_reasoning_effort: "low".into(),
        }],
        ..model_catalog::ModelSelectionState::default()
    };

    assert_eq!(state.available_model("GPT-5.6-LUNA"), Some("gpt-5.6-luna"));
    assert_eq!(
        state.available_model("provider-coder"),
        Some("provider-coder")
    );
    assert_eq!(state.available_model("gpt-5.6-sol"), None);
}

#[test]
fn renderer_model_catalog_keeps_supported_models_before_configured_models() {
    let mut config = CodeyConfig::default();
    config.profiles[0].source_provider_id = Some("source-provider".into());
    let official_models = [
        ("gpt-5.6-sol", "GPT-5.6-Sol"),
        ("gpt-5.6-terra", "GPT-5.6-Terra"),
        ("gpt-5.6-luna", "GPT-5.6-Luna"),
        ("gpt-5.5", "GPT-5.5"),
        ("gpt-5.4", "GPT-5.4"),
        ("gpt-5.4-mini", "GPT-5.4-Mini"),
        ("gpt-5.3-codex-spark", "GPT-5.3-Codex-Spark"),
    ]
    .into_iter()
    .map(
        |(slug, display_name)| model_catalog::OfficialModelAvailability {
            slug: slug.into(),
            display_name: display_name.into(),
            supported: !matches!(slug, "gpt-5.6-terra" | "gpt-5.4-mini"),
            supported_reasoning_efforts: vec![
                "low".into(),
                "medium".into(),
                "high".into(),
                "xhigh".into(),
            ],
            default_reasoning_effort: "low".into(),
        },
    )
    .collect::<Vec<_>>();
    let model_state = model_catalog::ModelSelectionState {
        official_model_ids: official_models
            .iter()
            .map(|model| model.slug.clone())
            .collect(),
        official_models,
        third_party_models: vec!["provider-fast-coder".into()],
        third_party_model_metadata: Vec::new(),
        manual_third_party_models: vec!["provider-fast-coder".into()],
        upstream_models: vec!["provider-fast-coder".into()],
        synced_ultrafast_models: Vec::new(),
        default_model: "gpt-5.6-sol".into(),
    };

    let catalog = renderer_model_catalog_value(&config, &model_state);

    assert_eq!(
        catalog["models"],
        json!([
            "source-provider/gpt-5.6-sol",
            "source-provider/gpt-5.6-luna",
            "source-provider/gpt-5.5",
            "source-provider/gpt-5.4",
            "source-provider/gpt-5.3-codex-spark",
            "source-provider/provider-fast-coder"
        ])
    );
    assert_eq!(catalog["default_model"], "source-provider/gpt-5.6-sol");
    assert_eq!(catalog["model_provider"], "codey_router");
    assert_eq!(
        catalog["model_metadata"][0],
        json!({
            "model": "source-provider/gpt-5.6-sol",
            "display_name": "[默认] gpt-5.6-sol",
            "route_name": "默认配置",
            "route_prefix": "默认",
            "provider_id": "codey_router",
            "supports_remote_compaction": false,
            "prefer_websockets": false,
            "supports_native_web_search": false,
            "supports_image_detail_original": true,
            "source_model": "gpt-5.6-sol",
            "official_account": false,
            "route_provider_id": "source-provider",
            "upstream_model": "gpt-5.6-sol",
            "model_display_name": "gpt-5.6-sol",
            "supported_reasoning_efforts": ["low", "medium", "high", "xhigh"],
            "default_reasoning_effort": "low",
        })
    );
    assert_eq!(
        catalog["model_metadata"][5],
        json!({
            "model": "source-provider/provider-fast-coder",
            "display_name": "[默认] provider-fast-coder",
            "route_name": "默认配置",
            "route_prefix": "默认",
            "provider_id": "codey_router",
            "supports_remote_compaction": false,
            "prefer_websockets": false,
            "supports_native_web_search": false,
            "supports_image_detail_original": true,
            "source_model": "provider-fast-coder",
            "official_account": false,
            "route_provider_id": "source-provider",
            "upstream_model": "provider-fast-coder",
            "model_display_name": "provider-fast-coder",
            "supported_reasoning_efforts": ["low", "medium", "high", "xhigh"],
            "default_reasoning_effort": "low",
        })
    );
    assert_eq!(catalog["model_metadata"].as_array().unwrap().len(), 6);
}

#[test]
fn renderer_model_catalog_uses_per_third_party_reasoning_metadata() {
    let mut config = CodeyConfig::default();
    config.profiles[0].source_provider_id = Some("source-provider".into());
    let model_state = model_catalog::ModelSelectionState {
        third_party_models: vec!["gpt-5.6-sol".into(), "provider-fast-coder".into()],
        third_party_model_metadata: vec![
            model_catalog::ThirdPartyModelAvailability {
                slug: "gpt-5.6-sol".into(),
                supported_reasoning_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                    "max".into(),
                    "ultra".into(),
                ],
                auto_supported_reasoning_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                    "max".into(),
                    "ultra".into(),
                ],
                reasoning_efforts: Vec::new(),
                default_reasoning_effort: "low".into(),
            },
            model_catalog::ThirdPartyModelAvailability {
                slug: "provider-fast-coder".into(),
                supported_reasoning_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                ],
                auto_supported_reasoning_efforts: vec![
                    "low".into(),
                    "medium".into(),
                    "high".into(),
                    "xhigh".into(),
                ],
                reasoning_efforts: Vec::new(),
                default_reasoning_effort: "low".into(),
            },
        ],
        default_model: "gpt-5.6-sol".into(),
        ..model_catalog::ModelSelectionState::default()
    };

    let catalog = renderer_model_catalog_value(&config, &model_state);
    let metadata = catalog["model_metadata"].as_array().unwrap();
    let sol = metadata
        .iter()
        .find(|entry| entry["model"] == "source-provider/gpt-5.6-sol")
        .unwrap();
    assert_eq!(
        sol["supported_reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh", "max", "ultra"])
    );
    let custom = metadata
        .iter()
        .find(|entry| entry["model"] == "source-provider/provider-fast-coder")
        .unwrap();
    assert_eq!(
        custom["supported_reasoning_efforts"],
        json!(["low", "medium", "high", "xhigh"])
    );
}

#[test]
fn renderer_model_catalog_routes_official_account_models_through_the_codey_router_carrier() {
    let mut config = CodeyConfig {
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    };
    config.profiles[0].source_provider_id = Some("openai".into());
    config.profiles[0].auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    config.profiles[0].short_name.clear();
    config.profiles[0].normalize();
    config.upstream_speed_tiers_by_provider.insert(
        "openai".into(),
        BTreeMap::from([(
            "gpt-5.6-sol".into(),
            model_catalog::ModelSpeedTiers::default(),
        )]),
    );
    let model_state = model_catalog::ModelSelectionState {
        official_models: vec![model_catalog::OfficialModelAvailability {
            slug: "gpt-5.6-sol".into(),
            display_name: "GPT-5.6-Sol".into(),
            supported: true,
            supported_reasoning_efforts: vec!["low".into(), "medium".into()],
            default_reasoning_effort: "low".into(),
        }],
        default_model: "gpt-5.6-sol".into(),
        ..model_catalog::ModelSelectionState::default()
    };

    let catalog = renderer_model_catalog_value(&config, &model_state);

    assert_eq!(catalog["models"], json!(["gpt-5.6-sol"]));
    assert_eq!(catalog["default_model"], "gpt-5.6-sol");
    assert_eq!(
        catalog["model_provider"],
        crate::local_router::ROUTER_PROVIDER_ID
    );
    assert_eq!(
        catalog["model_metadata"][0],
        json!({
            "model": "gpt-5.6-sol",
            "display_name": "[默认] gpt-5.6-sol",
            "route_name": "默认配置",
            "route_prefix": "默认",
            "provider_id": crate::local_router::ROUTER_PROVIDER_ID,
            "supports_remote_compaction": true,
            "prefer_websockets": true,
            "supports_native_web_search": true,
            "supports_image_detail_original": true,
            "source_model": "gpt-5.6-sol",
            "official_account": true,
            "route_provider_id": "openai",
            "upstream_model": "gpt-5.6-sol",
            "model_display_name": "gpt-5.6-sol",
            "supported_reasoning_efforts": ["low", "medium"],
            "default_reasoning_effort": "low",
            "service_tiers": [{"id":"priority", "name":"Fast", "description":"1.5x speed, increased usage"}],
            "additional_speed_tiers": ["fast"],
        })
    );
}

#[test]
fn renderer_catalog_uses_saved_config_only_without_an_applied_runtime() {
    let applied = CodeyConfig::default();
    let mut current = applied.clone();
    let mut third_party = crate::config::ProviderProfile::new("第三方线路");
    third_party.base_url = "https://api.example.test/v1".into();
    current.active_profile_id = third_party.id.clone();
    current.profiles.push(third_party);

    assert!(std::ptr::eq(
        model_catalog_config_for_runtime(&current, Some(&applied), None),
        &applied
    ));

    current.profiles.last_mut().unwrap().official_account = true;
    assert!(std::ptr::eq(
        model_catalog_config_for_runtime(&current, Some(&applied), None),
        &applied
    ));
    assert!(std::ptr::eq(
        model_catalog_config_for_runtime(&current, None, None),
        &current
    ));
}

#[test]
fn renderer_catalog_keeps_hot_reloaded_routes_when_websockets_are_pending_restart() {
    let startup = CodeyConfig::default();
    let mut delivered = startup.clone();
    for (id, models) in [
        (
            "new-route",
            vec!["gpt-6-astra".into(), "gpt-5.6-sol".into()],
        ),
        ("local-route", vec!["gpt-6-astra".into()]),
    ] {
        let mut route = crate::config::ProviderProfile::new(id);
        route.id = id.into();
        route.base_url = "http://127.0.0.1:18080/v1".into();
        delivered.profiles.push(route);
        delivered
            .selected_models_by_provider
            .insert(id.into(), models);
    }
    assert!(runtime_supports_current_routes_for_hot_reload(
        &startup, &delivered
    ));

    let mut pending = delivered.clone();
    pending.profiles.last_mut().unwrap().supports_websockets = true;
    assert!(!provider_route_restart_required_for_runtime(
        &startup, &pending
    ));
    let catalog_config =
        model_catalog_config_for_runtime(&pending, Some(&startup), Some(&delivered));
    assert_eq!(catalog_config, &delivered);
    assert!(!catalog_config.profiles.last().unwrap().supports_websockets);
    let models = catalog_config.runtime_model_targets();
    for (provider, model) in [
        ("new-route", "gpt-6-astra"),
        ("new-route", "gpt-5.6-sol"),
        ("local-route", "gpt-6-astra"),
    ] {
        assert!(
            models
                .iter()
                .any(|target| { target.provider_id == provider && target.upstream_model == model })
        );
    }
    assert!(std::ptr::eq(
        model_catalog_config_for_runtime(&delivered, Some(&startup), Some(&startup)),
        &startup,
    ));
}

#[test]
fn renderer_catalog_waits_for_commit_even_for_model_only_changes() {
    let applied = CodeyConfig::default();
    let mut current = applied.clone();
    current.default_model = "provider-default".into();

    assert!(std::ptr::eq(
        model_catalog_config_for_runtime(&current, Some(&applied), None),
        &applied
    ));
}

#[test]
fn model_hot_reload_ignores_empty_declarations_and_delivers_reasoning_changes() {
    let applied = CodeyConfig::default();
    let mut current = applied.clone();
    current.default_model = "new-model".into();
    current
        .model_context_by_provider
        .insert("route".into(), Default::default());
    current
        .model_reasoning_efforts_by_provider
        .insert("route".into(), Default::default());

    for (baseline, saved) in [(&applied, &current), (&current, &applied)] {
        assert!(runtime_supports_current_routes_for_hot_reload(
            baseline, saved
        ));
        assert!(std::ptr::eq(
            model_catalog_config_for_runtime(saved, Some(baseline), None),
            baseline,
        ));
        assert!(!provider_route_restart_required_for_runtime(
            baseline, saved
        ));
    }

    let mut changed = current.clone();
    changed.model_reasoning_efforts_by_provider.insert(
        "route".into(),
        BTreeMap::from([(
            "new-model".to_string(),
            vec![crate::config::ModelReasoningEffort {
                level: "low".into(),
                value: "low".into(),
            }],
        )]),
    );
    for (baseline, saved) in [(&current, &changed), (&changed, &current)] {
        assert!(runtime_supports_current_routes_for_hot_reload(
            baseline, saved
        ));
        assert!(std::ptr::eq(
            model_catalog_config_for_runtime(saved, Some(baseline), None),
            baseline,
        ));
        assert!(!provider_route_restart_required_for_runtime(
            baseline, saved
        ));
    }
}

#[test]
fn model_hot_reload_delivers_context_budget_changes_in_router_mode_and_pins_in_native_mode() {
    let mut applied = CodeyConfig::default();
    applied
        .model_context_by_provider
        .insert("route".into(), Default::default());
    let mut changed = applied.clone();
    changed
        .model_context_by_provider
        .get_mut("route")
        .unwrap()
        .insert(
            "new-model".into(),
            crate::config::ModelContextConfig {
                context_window_tokens: 100_000,
                auto_compact_token_limit: None,
                reserve_output_tokens: None,
            },
        );
    changed.model_reasoning_efforts_by_provider.insert(
        "route".into(),
        BTreeMap::from([(
            "new-model".to_string(),
            vec![crate::config::ModelReasoningEffort {
                level: "low".into(),
                value: "low".into(),
            }],
        )]),
    );

    for (baseline, saved) in [(&applied, &changed), (&changed, &applied)] {
        assert!(runtime_supports_current_routes_for_hot_reload(
            baseline, saved
        ));
        assert!(std::ptr::eq(
            model_catalog_config_for_runtime(saved, Some(baseline), None),
            baseline,
        ));
        assert!(!provider_route_restart_required_for_runtime(
            baseline, saved
        ));
    }

    let mut native_applied = applied.clone();
    native_applied.local_router_enabled = false;
    let mut native_changed = changed.clone();
    native_changed.local_router_enabled = false;
    assert!(!runtime_supports_current_routes_for_hot_reload(
        &native_applied,
        &native_changed
    ));
    assert!(provider_route_restart_required_for_runtime(
        &native_applied,
        &native_changed
    ));
}

#[test]
fn pinned_launch_transport_keeps_reasoning_declarations_for_hot_reload() {
    let mut applied = CodeyConfig::default();
    applied
        .model_context_by_provider
        .insert("route".into(), Default::default());
    applied
        .model_context_by_provider
        .get_mut("route")
        .unwrap()
        .insert(
            "new-model".into(),
            crate::config::ModelContextConfig {
                context_window_tokens: 100_000,
                auto_compact_token_limit: None,
                reserve_output_tokens: None,
            },
        );
    let mut current = applied.clone();
    current
        .model_context_by_provider
        .get_mut("route")
        .unwrap()
        .get_mut("new-model")
        .unwrap()
        .context_window_tokens = 200_000;
    current.model_reasoning_efforts_by_provider.insert(
        "route".into(),
        BTreeMap::from([(
            "new-model".to_string(),
            vec![crate::config::ModelReasoningEffort {
                level: "high".into(),
                value: "high".into(),
            }],
        )]),
    );

    let pinned = config_with_launch_pinned_transport(&applied, &current);
    assert_eq!(
        pinned.model_context_by_provider,
        applied.model_context_by_provider
    );
    assert_eq!(
        pinned.model_reasoning_efforts_by_provider,
        current.model_reasoning_efforts_by_provider,
    );
}

#[test]
fn model_hot_reload_keeps_startup_capabilities_pending_without_blocking_other_routes() {
    for (websockets, web_search) in [(false, false), (true, false), (false, true)] {
        let mut route = crate::config::ProviderProfile::new("Models");
        route.id = "models".into();
        route.base_url = "https://models.example/v1".into();
        route.supports_websockets = websockets;
        route.supports_native_web_search = web_search;
        let mut other = crate::config::ProviderProfile::new("Other");
        other.id = "other".into();
        other.base_url = "https://other.example/v1".into();
        let applied = CodeyConfig {
            active_profile_id: route.id.clone(),
            profiles: vec![route, other],
            selected_models_by_provider: std::collections::BTreeMap::from([
                ("models".into(), vec!["model-a".into()]),
                ("other".into(), vec!["other-a".into()]),
            ]),
            ..CodeyConfig::default()
        };
        let mut current = applied.clone();
        current
            .selected_models_by_provider
            .insert("models".into(), vec!["model-a".into(), "model-b".into()]);
        current
            .selected_models_by_provider
            .insert("other".into(), vec!["other-b".into()]);
        assert!(std::ptr::eq(
            model_catalog_config_for_runtime(&current, Some(&applied), Some(&current)),
            &current,
        ));
        // 线路能力开关未变化时，新增或删除模型直接随热更新目录生效，不要求重启。
        assert!(!config_requires_restart_with_route_status(
            provider_route_restart_required_for_runtime(&applied, &current),
            &applied,
            &current,
        ));
        let mut capability_change = applied.clone();
        capability_change.profiles[0].supports_native_web_search = !web_search;
        assert!(runtime_supports_current_routes_for_hot_reload(
            &applied,
            &capability_change
        ));
        assert!(!provider_route_restart_required_for_runtime(
            &applied,
            &capability_change
        ));
    }
}

#[test]
fn speed_declarations_hot_reload_without_restart() {
    let mut route = crate::config::ProviderProfile::new("Relay");
    route.id = "relay".into();
    route.base_url = "https://relay.example/v1".into();
    let applied = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        selected_models_by_provider: BTreeMap::from([("relay".into(), vec!["gpt-6-astra".into()])]),
        ..CodeyConfig::default()
    };
    let mut updated = applied.clone();
    updated.model_ultrafast_by_provider.insert(
        "relay".into(),
        BTreeMap::from([("gpt-6-astra".into(), true)]),
    );
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &updated
    ));
    assert!(!config_requires_restart_with_route_status(
        false, &applied, &updated
    ));
    let mut declared = applied.clone();
    let tiers = model_catalog::ModelSpeedTiers::from_model(&json!({
        "service_tiers": [{"id":"ultrafast","name":"New name","description":"From upstream"}]
    }))
    .unwrap();
    declared.upstream_speed_tiers_by_provider.insert(
        "relay".into(),
        BTreeMap::from([("gpt-6-astra".into(), tiers.clone())]),
    );
    assert!(!config_requires_restart_with_route_status(
        false, &updated, &declared
    ));
    assert!(!config_requires_restart_with_route_status(
        false, &declared, &applied
    ));
    let mut extra = declared.clone();
    extra
        .selected_models_by_provider
        .get_mut("relay")
        .unwrap()
        .push("model-b".into());
    assert!(!config_requires_restart_with_route_status(
        false, &declared, &extra
    ));
    let mut newly_synced_with_speed = declared.clone();
    newly_synced_with_speed
        .selected_models_by_provider
        .get_mut("relay")
        .unwrap()
        .push("gpt-6.3-astra".into());
    newly_synced_with_speed
        .upstream_speed_tiers_by_provider
        .get_mut("relay")
        .unwrap()
        .insert("gpt-6.3-astra".into(), tiers);
    newly_synced_with_speed.model_ultrafast_by_provider.insert(
        "relay".into(),
        BTreeMap::from([("gpt-6.3-astra".into(), true)]),
    );
    assert!(!config_requires_restart_with_route_status(
        false,
        &declared,
        &newly_synced_with_speed
    ));
}

#[test]
fn official_account_route_lifecycle_and_siwc_toggle_hot_reload_in_router_mode() {
    let mut official = crate::config::ProviderProfile::new("官方账号1");
    official.id = "codey-official-account-a".into();
    official.source_provider_id = Some("codey-official-account-a".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.official_account = true;
    official.official_account_id = Some("acct-a".into());
    official.normalize();

    let applied = CodeyConfig {
        local_router_enabled: true,
        active_profile_id: official.id.clone(),
        profiles: vec![official.clone()],
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    };

    // 切换 SIWC 直连与代理并发设置不要求重启。
    let mut with_siwc = applied.clone();
    with_siwc.profiles[0].official_siwc = true;
    with_siwc.profiles[0].upstream_proxy = "http://127.0.0.1:7890".into();
    with_siwc.profiles[0].max_concurrency = 4;
    assert!(!provider_route_restart_required_for_runtime(
        &applied, &with_siwc
    ));

    // 新增第二个官方账号路线与删除原有官方账号路线均不要求重启。
    let mut second = official.clone();
    second.id = "codey-official-account-b".into();
    second.source_provider_id = Some("codey-official-account-b".into());
    second.official_account_id = Some("acct-b".into());
    let mut added = applied.clone();
    added.profiles.push(second.clone());
    assert!(!provider_route_restart_required_for_runtime(
        &applied, &added
    ));
    let mut swapped = applied.clone();
    swapped.profiles = vec![second];
    assert!(!provider_route_restart_required_for_runtime(
        &applied, &swapped
    ));
}

#[test]
fn restart_sensitive_config_changes_are_detected() {
    let applied = CodeyConfig::default();

    let mut local_router_change = applied.clone();
    local_router_change.local_router_enabled = false;
    assert!(config_requires_restart(&applied, &local_router_change));

    let mut model_change = applied.clone();
    let provider_id = model_change.current_provider_id().unwrap().to_string();
    model_change
        .selected_models_by_provider
        .insert(provider_id, vec!["third-party-model".into()]);
    assert!(!config_requires_restart(&applied, &model_change));

    let mut default_model_change = applied.clone();
    default_model_change.default_model = "provider-default".into();
    assert!(!config_requires_restart(&applied, &default_model_change));

    // 本地路由模式下会话错误重试次数随输入中继热生效；关闭本地路由（原生模式）时仍需重启。
    let mut stream_retry_change = applied.clone();
    stream_retry_change.stream_max_retries += 1;
    assert!(!config_requires_restart(&applied, &stream_retry_change));
    let mut native_applied = applied.clone();
    native_applied.local_router_enabled = false;
    let mut native_retry_change = native_applied.clone();
    native_retry_change.stream_max_retries += 1;
    assert!(config_requires_restart(
        &native_applied,
        &native_retry_change
    ));

    let mut gpu_mode_change = applied.clone();
    gpu_mode_change.gpu_launch_mode = crate::config::GpuLaunchMode::DisableGpuRasterization;
    assert!(config_requires_restart(&applied, &gpu_mode_change));

    let mut account_usage_change = applied.clone();
    account_usage_change.show_account_usage_in_header = true;
    assert!(!config_requires_restart(&applied, &account_usage_change));

    let mut disabled_subagent_change = applied.clone();
    disabled_subagent_change.subagent_model = "gpt-5.6-sol".into();
    assert!(!config_requires_restart(
        &applied,
        &disabled_subagent_change
    ));

    let mut enabled_subagents = applied.clone();
    enabled_subagents.subagent_optimization = true;
    let mut changed_subagent = enabled_subagents.clone();
    changed_subagent.subagent_model = "gpt-5.6-sol".into();
    changed_subagent.subagent_reasoning_effort = "high".into();
    assert!(!config_requires_restart(
        &enabled_subagents,
        &changed_subagent
    ));

    let mut changed_task_role = enabled_subagents.clone();
    changed_task_role.subagent_roles.insert(
        crate::config::SUBAGENT_ROLE_EXPLORER.into(),
        crate::config::SubagentRoleConfig::new("gpt-5.6-sol", "high"),
    );
    assert!(!config_requires_restart(
        &enabled_subagents,
        &changed_task_role
    ));
    for enabled in [false, true] {
        changed_task_role
            .subagent_roles
            .get_mut(crate::config::SUBAGENT_ROLE_EXPLORER)
            .unwrap()
            .enabled = enabled;
        assert!(!config_requires_restart(
            &enabled_subagents,
            &changed_task_role
        ));
    }

    let mut two_routes = applied;
    let mut second_route = crate::config::ProviderProfile::new("Route B");
    second_route.base_url = "https://route-b.example/v1".into();
    second_route.api_key = "route-b-key".into();
    second_route.normalize();
    two_routes.profiles.push(second_route.clone());
    let mut projection_only_change = two_routes.clone();
    projection_only_change.active_profile_id = second_route.id;
    assert!(!config_requires_restart(
        &two_routes,
        &projection_only_change
    ));
}

#[test]
fn request_log_only_config_changes_do_not_require_restart() {
    let applied = CodeyConfig::default();
    let mut current = applied.clone();
    current.route_request_log.enabled = true;
    current.route_request_log.backend = crate::config::RouteRequestLogBackend::Sqlite;

    assert!(!config_requires_restart(&applied, &current));
}

#[test]
fn request_log_hot_reload_status_contract_is_stable() {
    let cases = [
        (
            RouteRequestLogHotReloadStatus::NotApplicable,
            "not_applicable",
            false,
        ),
        (
            RouteRequestLogHotReloadStatus::Unchanged,
            "unchanged",
            false,
        ),
        (RouteRequestLogHotReloadStatus::Enabled, "enabled", true),
        (RouteRequestLogHotReloadStatus::Disabled, "disabled", true),
        (
            RouteRequestLogHotReloadStatus::Superseded,
            "superseded",
            false,
        ),
        (RouteRequestLogHotReloadStatus::Failed, "failed", false),
    ];
    for (status, health, reloaded) in cases {
        let outcome = RouteRequestLogHotReloadOutcome {
            status,
            error: None,
        };
        assert_eq!(outcome.health(), health);
        assert_eq!(outcome.reloaded(), reloaded);
    }
    let failed = RouteRequestLogHotReloadOutcome::failed("sink failed");
    assert_eq!(failed.error(), Some("sink failed"));
}

#[cfg(any(windows, target_os = "macos"))]
#[tokio::test]
async fn shutdown_cancels_a_restart_waiting_for_the_runtime_lock() {
    let state = Arc::new(AppState::default());
    let _operation = state.runtime_operation.lock().await;
    let restart_pending = state.restart_operation_pending.notified();
    let response = schedule_restart_codey_runtime(&state).await.unwrap();
    assert_eq!(response["status"], "restarting");
    tokio::time::timeout(Duration::from_secs(1), restart_pending)
        .await
        .expect("restart did not reach the runtime operation lock");

    tokio::time::timeout(Duration::from_secs(1), begin_shutdown(&state))
        .await
        .expect("shutdown waited on a restart blocked by the runtime lock");

    assert!(state.is_shutting_down());
    assert!(!state.restart_in_progress.load(Ordering::Acquire));
    assert!(state.restart_task.lock().await.is_none());
}

#[cfg(not(any(windows, target_os = "macos")))]
#[tokio::test]
async fn restart_rejects_unsupported_runtime_platform() {
    let state = Arc::new(AppState::default());
    let error = schedule_restart_codey_runtime(&state).await.unwrap_err();
    assert_eq!(
        error,
        crate::codex_config::unsupported_runtime_platform_message()
    );
}

#[tokio::test]
async fn shutdown_rejects_new_runtime_launches_and_restarts() {
    let state = Arc::new(AppState::default());
    begin_shutdown(&state).await;

    assert!(
        launch_codey_inner(&state)
            .await
            .unwrap_err()
            .to_string()
            .contains("正在退出")
    );
    assert!(
        schedule_restart_codey_runtime(&state)
            .await
            .unwrap_err()
            .contains("正在退出")
    );
}

#[test]
fn live_config_changes_do_not_require_restart() {
    let applied = CodeyConfig::default();
    let mut current = applied.clone();
    current.webhook.channels.push(NotificationChannelConfig {
        url: "https://example.test/webhook".into(),
        ..NotificationChannelConfig::default()
    });

    assert!(!config_requires_restart(&applied, &current));
}

#[tokio::test]
async fn runtime_status_does_not_wait_for_a_lifecycle_operation() {
    let state = Arc::new(AppState::default());
    runtime_status(&state).await.unwrap();
    let _operation = state.runtime_operation.lock().await;

    let status = tokio::time::timeout(Duration::from_millis(100), runtime_status(&state))
        .await
        .expect("runtime status should not wait for the lifecycle operation lock")
        .unwrap();

    assert_eq!(status["running"], false);
}

#[tokio::test]
async fn runtime_status_exposes_cached_available_update() {
    let state = Arc::new(AppState::default());
    *state.config.write().await = CodeyConfig::default();
    *state.available_update.write().await = Some(UpdateCheck {
        current_version: "1.0.0".to_string(),
        latest_version: "2.0.0".to_string(),
        update_available: true,
        selected_asset: None,
        release_notes: None,
        publish_id: None,
        policy_id: None,
        rollback: None,
    });

    let status = runtime_status(&state).await.unwrap();

    assert_eq!(status["availableUpdate"]["currentVersion"], "1.0.0");
    assert_eq!(status["availableUpdate"]["latestVersion"], "2.0.0");
    assert_eq!(status["availableUpdate"]["updateAvailable"], true);
    assert_eq!(status["codeyUpdatePolicy"], "stable");
    state.config.write().await.codey_update_policy = crate::config::CodeyUpdatePolicy::Off;
    assert_eq!(
        runtime_status(&state).await.unwrap()["codeyUpdatePolicy"],
        "off"
    );
}

#[test]
fn successful_startup_model_sync_keeps_only_enabled_route_models() {
    let mut config = CodeyConfig::default();
    let provider_id = config.current_provider_id().unwrap().to_string();
    config.selected_models_by_provider.insert(
        provider_id,
        vec!["provider-fast-coder".into(), "provider-missing".into()],
    );
    let synced = config_with_current_provider_models(
        &config,
        vec!["gpt-5.6-sol".into(), "provider-fast-coder".into()],
    );
    let home = tempfile::tempdir().unwrap();

    let state = model_catalog::selection_state(
        home.path(),
        false,
        synced.upstream_models_snapshot(),
        synced.selected_models(),
        synced.default_model(),
    )
    .unwrap();

    assert!(state.official_models.is_empty());
    assert_eq!(state.third_party_models, ["provider-fast-coder"]);
}

#[test]
fn failed_startup_model_sync_does_not_inject_unconfirmed_official_models() {
    let mut config = CodeyConfig::default();
    let provider_id = config.current_provider_id().unwrap().to_string();
    config
        .selected_models_by_provider
        .insert(provider_id.clone(), vec!["provider-fast-coder".into()]);
    config.default_model = format!("{provider_id}/provider-fast-coder");
    let (fallback_models, synced) = startup_model_sync_models_or_fallback(Vec::new(), None);
    assert!(!synced);
    assert!(fallback_models.is_empty());
    let fallback = config_with_current_provider_models(&config, fallback_models);
    let home = tempfile::tempdir().unwrap();

    let state = model_catalog::selection_state(
        home.path(),
        false,
        fallback.upstream_models_snapshot(),
        fallback.selected_models(),
        fallback.default_model(),
    )
    .unwrap();

    assert!(state.official_models.is_empty());
    assert!(state.third_party_models.is_empty());
    assert!(state.default_model.is_empty());
}

#[test]
fn failed_startup_model_sync_preserves_a_saved_manual_selection() {
    let saved = vec!["gpt-5.6-luna".into(), "provider-manual-model".into()];

    let (fallback_models, synced) = startup_model_sync_models_or_fallback(Vec::new(), Some(&saved));

    assert!(!synced);
    assert_eq!(fallback_models, saved);
}

#[test]
fn successful_model_sync_preserves_user_confirmed_other_models() {
    let merged = preserve_selected_third_party_models(
        vec!["gpt-5.6-sol".into(), "provider-listed".into()],
        &[
            "provider-manual".into(),
            "provider-listed".into(),
            "gpt-5.4".into(),
        ],
    );

    assert_eq!(
        merged,
        [
            "gpt-5.6-sol",
            "provider-listed",
            "provider-manual",
            "gpt-5.4",
        ]
    );
}

#[test]
fn manual_model_selection_deletion_removes_saved_other_model_support() {
    let official = model_catalog::default_official_model_slugs();
    let deleted =
        validate_deleted_third_party_models(&official, &["provider-manual".into()]).unwrap();
    let mut supported_models = vec!["gpt-5.6-sol".into()];

    preserve_selected_third_party_models_except(
        &mut supported_models,
        &[
            "provider-listed".into(),
            "provider-manual".into(),
            "gpt-5.4".into(),
        ],
        &deleted,
    );
    preserve_selected_third_party_models_except(
        &mut supported_models,
        &["provider-listed".into()],
        &std::collections::HashSet::new(),
    );

    assert_eq!(
        supported_models,
        ["gpt-5.6-sol", "provider-listed", "gpt-5.4"]
    );
}

#[test]
fn manual_model_selection_deletion_rejects_official_models() {
    let official = model_catalog::default_official_model_slugs();

    let error =
        validate_deleted_third_party_models(&official, &[" GPT-5.6-SOL ".into()]).unwrap_err();

    assert!(error.contains("官方模型"));
}

#[test]
fn manual_model_selection_separates_official_and_other_models() {
    let official = model_catalog::default_official_model_slugs();

    let (supported_official, selected_third_party) = validate_manual_model_selection(
        &official,
        &["gpt-5.6-luna".into(), "gpt-5.5".into()],
        &[
            " provider-manual-model ".into(),
            "provider-manual-model".into(),
        ],
    )
    .unwrap();

    assert_eq!(supported_official, ["gpt-5.6-luna", "gpt-5.5"]);
    assert_eq!(selected_third_party, ["provider-manual-model"]);
}

#[test]
fn manual_model_selection_rejects_official_models_in_the_other_model_input() {
    let official = model_catalog::default_official_model_slugs();

    let error =
        validate_manual_model_selection(&official, &[], &[" GPT-5.6-SOL ".into()]).unwrap_err();

    assert!(error.contains("已在官方模型列表中"));
}

#[test]
fn codex_launch_proxy_change_requires_restart() {
    let applied = CodeyConfig::default();
    let mut current = applied.clone();
    current.codex_launch_proxy = "http://127.0.0.1:7890".into();
    assert!(config_requires_restart_with_route_status(
        false, &applied, &current
    ));
}

#[test]
fn misc_model_hot_reloads_when_input_relay_was_installed_at_launch() {
    let mut applied = CodeyConfig::default();
    let provider_id = applied.current_provider_id().unwrap().to_string();
    applied
        .selected_models_by_provider
        .insert(provider_id.clone(), vec!["m1".into(), "m2".into()]);
    applied.misc_model = format!("{provider_id}/m1");
    let mut changed = applied.clone();
    changed.misc_model = format!("{provider_id}/m2");
    assert!(!config_requires_restart(&applied, &changed));
    changed.misc_model.clear();
    assert!(!config_requires_restart(&applied, &changed));

    let mut direct_no_relay = applied;
    direct_no_relay.local_router_enabled = false;
    direct_no_relay.olem_enabled = false;
    direct_no_relay.misc_model.clear();
    let mut direct_set = direct_no_relay.clone();
    direct_set.misc_model = format!("{provider_id}/m1");
    assert!(config_requires_restart(&direct_no_relay, &direct_set));
}

#[tokio::test]
async fn official_catalog_budget_drift_requires_restart_without_config_changes() {
    let home = tempfile::tempdir().unwrap();
    let mut profile = ProviderProfile::new("Official");
    profile.source_provider_id = Some("openai".into());
    profile.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    profile.normalize();
    let selected = BTreeMap::from([("openai".into(), vec!["gpt-5.6-sol".into()])]);
    let config = CodeyConfig {
        local_router_enabled: false,
        official_account_available_this_launch: true,
        active_profile_id: profile.id.clone(),
        profiles: vec![profile],
        selected_models_by_provider: selected.clone(),
        upstream_models_by_provider: selected,
        ..Default::default()
    }
    .normalize();
    let path = home.path().join(model_catalog::relative_path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({"models": [{
            "slug": "gpt-5.6-sol", "context_window": 400000,
            "auto_compact_token_limit": 240000, "effective_context_window_percent": 95,
            "description": "Official", "base_instructions": "Instructions",
            "codey_context_source": "official_catalog"
        }]}))
        .unwrap(),
    )
    .unwrap();
    let runtime = Arc::new(
        CodeyRuntime::for_model_delivery_test(config.clone(), "", None)
            .with_context_budgets_for_test(home.path(), Some(&path)),
    );
    let state = Arc::new(AppState {
        config: tokio::sync::RwLock::new(config.clone()),
        runtime: tokio::sync::Mutex::new(Some(Arc::clone(&runtime))),
        ..Default::default()
    });
    assert!(!runtime_config_requires_restart(&state, &config).await);
    let mut catalog = json!({"model_metadata": [{
        "model": "gpt-5.6-sol", "context_window": 400000,
        "route_provider_id": "openai", "upstream_model": "gpt-5.6-sol", "official_account": true,
        "auto_compact_token_limit": 360000, "effective_context_window_percent": 95,
        "codey_context_source": "official_catalog"
    }]});
    runtime.apply_renderer_context_budgets(&mut catalog, &config);
    runtime.mark_model_config_applied(&config).await;
    std::fs::remove_file(&path).unwrap();
    for _ in 0..3 {
        assert!(runtime_config_requires_restart(&state, &config).await);
        assert_eq!(
            runtime_status(&state).await.unwrap()["restartRequired"],
            true
        );
    }
}

#[tokio::test]
async fn routed_official_catalog_budget_drift_hot_reloads_and_unleased_global_budget_requests_restart()
 {
    let mut profile = crate::config::ProviderProfile::new("Official");
    profile.source_provider_id = Some("openai".into());
    profile.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    profile.normalize();
    let selected = BTreeMap::from([("openai".into(), vec!["gpt-5.6-sol".into()])]);
    let config = CodeyConfig {
        local_router_enabled: true,
        official_account_available_this_launch: true,
        active_profile_id: profile.id.clone(),
        profiles: vec![profile],
        selected_models_by_provider: selected.clone(),
        upstream_models_by_provider: selected,
        ..Default::default()
    }
    .normalize();
    let global = crate::codex_config::GlobalContextBudget::from_document(
        &"model_context_window = 128000".parse().unwrap(),
    );
    let runtime = Arc::new(
        CodeyRuntime::for_model_delivery_test(config.clone(), "", None)
            .with_global_context_budget_for_test(global, false),
    );
    let state = Arc::new(AppState {
        config: tokio::sync::RwLock::new(config.clone()),
        runtime: tokio::sync::Mutex::new(Some(Arc::clone(&runtime))),
        ..Default::default()
    });
    let mut catalog = json!({"model_metadata": [{
        "model": "gpt-5.6-sol", "context_window": 400000,
        "route_provider_id": "openai", "upstream_model": "gpt-5.6-sol", "official_account": true,
        "auto_compact_token_limit": 360000, "effective_context_window_percent": 95,
        "codey_context_source": "official_catalog"
    }]});
    runtime.apply_renderer_context_budgets(&mut catalog, &config);
    assert!(!runtime_config_requires_restart(&state, &config).await);

    let mut with_custom = config.clone();
    with_custom.model_context_by_provider.insert(
        "openai".into(),
        BTreeMap::from([(
            "gpt-5.6-sol".into(),
            crate::config::ModelContextConfig {
                context_window_tokens: 300_000,
                auto_compact_token_limit: None,
                reserve_output_tokens: None,
            },
        )]),
    );
    assert!(runtime_config_requires_restart(&state, &with_custom).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_transport_hot_reload_rebinds_unchanged_route_and_preflight_preserves_config() {
    let plugin_id = "test.transport.rebind";
    let spec = crate::codey_plugins::PluginRouteSpec {
        name: "插件传输".into(),
        base_url: "https://plugin.example/v1".into(),
        upstream_protocol: crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES.into(),
        models: vec!["plugin-model".into()],
        model_reasoning_efforts: BTreeMap::new(),
        headers: BTreeMap::new(),
        short_name: String::new(),
        transport: Some(
            serde_json::from_value(json!({"accountEmail": "user@example.com"})).unwrap(),
        ),
    };

    let mut config = CodeyConfig {
        local_router_enabled: true,
        ..CodeyConfig::default()
    };
    let route_id = crate::plugin_routes::upsert(&mut config, plugin_id, spec.clone(), true)
        .unwrap()
        .expect("plugin transport route should be registered");
    let provider_id = config
        .profiles
        .iter()
        .find(|profile| profile.id == route_id)
        .unwrap()
        .provider_id()
        .to_string();

    let gen1 = crate::codey_plugins::lifecycle::TestPlugin::new(plugin_id, |_, _| Ok(json!({})));
    let gen1_handle = gen1.clone();
    let router = crate::codey_plugins::transport::with_test_transport(
        plugin_id,
        gen1,
        crate::local_router::LocalRouter::start(&config),
    )
    .await
    .unwrap();
    let snapshot_handle = Arc::clone(&router.snapshot);
    let route_live = || {
        snapshot_handle
            .read()
            .unwrap()
            .routes
            .get(&provider_id)
            .and_then(|route| route.plugin_transport.as_ref())
            .is_some_and(crate::local_router::plugin_transport::Target::is_live_for_test)
    };
    assert!(route_live(), "初始传输路由应绑定到第一代插件实例");

    let runtime = Arc::new(CodeyRuntime::for_model_delivery_test(
        config.clone(),
        "",
        Some(router),
    ));
    let state = Arc::new(AppState {
        config: tokio::sync::RwLock::new(config.clone()),
        runtime: tokio::sync::Mutex::new(Some(runtime)),
        ..Default::default()
    });

    // 1) ValidateUpsert 校验失败时（如线路名无效），不改动配置也不破坏已有路由。
    let mut invalid_spec = spec.clone();
    invalid_spec.name = "   ".into();
    let validate_err = tokio::task::block_in_place(|| {
        apply_plugin_route_change(
            &state,
            plugin_id,
            crate::codey_plugins::RouteChange::ValidateUpsert {
                spec: Box::new(invalid_spec),
                create_if_missing: false,
            },
        )
    })
    .unwrap_err();
    assert!(!validate_err.is_empty());
    assert_eq!(*state.config.read().await, config);
    assert!(route_live());

    // 2) 模拟保存配置热重载：旧实例停用并替换为第二代实例，但 PluginRouteSpec 完全未变。
    gen1_handle.deactivate();
    assert!(!route_live(), "旧代插件停用后未重绑前路由应失效");

    let gen2 = crate::codey_plugins::lifecycle::TestPlugin::new(plugin_id, |_, _| Ok(json!({})));
    let _gen2_handle = gen2.clone();
    crate::codey_plugins::transport::with_test_transport(plugin_id, gen2, async {
        let (_, changed) = tokio::task::block_in_place(|| {
            apply_plugin_route_change(
                &state,
                plugin_id,
                crate::codey_plugins::RouteChange::Upsert {
                    spec: Box::new(spec.clone()),
                    create_if_missing: false,
                    rebind_transport: true,
                },
            )
        })
        .unwrap();
        assert!(!changed, "规格未变时不应重写配置文件");
    })
    .await;
    assert!(
        route_live(),
        "rebind_transport=true 必须在规格不变时立即重绑 LocalRouter 到新一代实例"
    );
}

#[tokio::test]
async fn single_official_launch_allows_third_party_misc_model_after_catalog_hot_reload() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("codex-home");
    let shared_catalog = home.join(model_catalog::relative_path());
    std::fs::create_dir_all(shared_catalog.parent().unwrap()).unwrap();
    let pointer_file = temp.path().join("runtime-model-catalog");
    let active_json = temp.path().join("runtime-active-model-catalog.json");

    std::fs::write(
        &shared_catalog,
        serde_json::to_vec(&json!({
            "models": [
                {
                    "slug": "gpt-5.4",
                    "description": "official",
                    "base_instructions": "test",
                    "context_window": 272000
                },
                {
                    "slug": "third/m1",
                    "description": "third party",
                    "base_instructions": "test",
                    "context_window": 200000
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let mut official = ProviderProfile::new("Official");
    official.id = "openai".into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.official_account = true;
    official.normalize();

    let initial = CodeyConfig {
        local_router_enabled: true,
        official_account_available_this_launch: true,
        active_profile_id: official.id.clone(),
        profiles: vec![official.clone()],
        selected_models_by_provider: BTreeMap::from([("openai".into(), vec!["gpt-5.4".into()])]),
        upstream_models_by_provider: BTreeMap::from([("openai".into(), vec!["gpt-5.4".into()])]),
        ..CodeyConfig::default()
    }
    .normalize();
    assert!(initial.uses_builtin_official_model_catalog());

    let mut third = ProviderProfile::new("Third");
    third.id = "third".into();
    third.base_url = "https://third.example/v1".into();
    third.api_key = "sk-test".into();
    third.normalize();

    let mut updated = initial.clone();
    updated.profiles.push(third);
    updated
        .selected_models_by_provider
        .insert("third".into(), vec!["m1".into()]);
    updated
        .upstream_models_by_provider
        .insert("third".into(), vec!["m1".into()]);
    updated.misc_model = "third/m1".into();

    let runtime = Arc::new(
        CodeyRuntime::for_model_delivery_test(initial.clone(), "", None)
            .with_runtime_catalog_sync_for_test(home, pointer_file, active_json),
    );
    let state = Arc::new(AppState {
        config: tokio::sync::RwLock::new(updated.clone()),
        runtime: tokio::sync::Mutex::new(Some(Arc::clone(&runtime))),
        ..Default::default()
    });
    assert!(!runtime.has_active_or_launch_model_catalog());
    assert!(runtime_config_requires_restart(&state, &updated).await);

    runtime
        .sync_active_runtime_model_catalog(temp.path(), &updated)
        .await
        .unwrap();
    assert!(runtime.has_active_or_launch_model_catalog());
    assert!(
        !runtime_config_requires_restart(&state, &updated).await,
        "单官方启动后热加载第三方目录时，设置第三方杂事模型不应误报需要重启"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_transport_spec_change_defers_router_sync_for_rollback_when_worker_active() {
    let temp = tempfile::tempdir().unwrap();
    let plugin_id = "test.transport.rollback";
    let spec_v1 = crate::codey_plugins::PluginRouteSpec {
        name: "插件传输".into(),
        base_url: "https://plugin-v1.example/v1".into(),
        upstream_protocol: crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES.into(),
        models: vec!["m1".into()],
        model_reasoning_efforts: BTreeMap::new(),
        headers: BTreeMap::new(),
        short_name: String::new(),
        transport: Some(serde_json::from_value(json!({"accountEmail": "v1@example.com"})).unwrap()),
    };
    let mut spec_v2 = spec_v1.clone();
    spec_v2.base_url = "https://plugin-v2.example/v1".into();
    spec_v2.models = vec!["m1".into(), "m2".into()];

    let mut config = CodeyConfig {
        local_router_enabled: true,
        ..CodeyConfig::default()
    };
    let route_id = crate::plugin_routes::upsert(&mut config, plugin_id, spec_v1.clone(), true)
        .unwrap()
        .expect("route registered");
    let provider_id = config
        .profiles
        .iter()
        .find(|profile| profile.id == route_id)
        .unwrap()
        .provider_id()
        .to_string();

    let gen1 = crate::codey_plugins::lifecycle::TestPlugin::new(plugin_id, |_, _| Ok(json!({})));
    let router = crate::codey_plugins::transport::with_test_transport(
        plugin_id,
        gen1,
        crate::local_router::LocalRouter::start(&config),
    )
    .await
    .unwrap();
    let snapshot_handle = Arc::clone(&router.snapshot);
    let runtime = Arc::new(CodeyRuntime::for_model_delivery_test(
        config.clone(),
        "",
        Some(router),
    ));
    let store = crate::config::ConfigStore::new(temp.path().join("config.json"));
    let state = Arc::new(AppState {
        store,
        config: tokio::sync::RwLock::new(config.clone()),
        runtime: tokio::sync::Mutex::new(Some(Arc::clone(&runtime))),
        runtime_handle: Some(tokio::runtime::Handle::current()),
        ..Default::default()
    });

    // 占住生命周期锁暂停后台 config_apply worker，确认规格变更时 apply_plugin_route_change
    // 不会提前覆写 LocalRouter（保留 v1 快照供 hot_reload_runtime_models 失败时回滚）。
    let lifecycle_guard = state.runtime_operation.lock().await;
    let gen2 = crate::codey_plugins::lifecycle::TestPlugin::new(plugin_id, |_, _| Ok(json!({})));
    crate::codey_plugins::transport::with_test_transport(plugin_id, gen2, async {
        let (_, changed) = tokio::task::block_in_place(|| {
            apply_plugin_route_change(
                &state,
                plugin_id,
                crate::codey_plugins::RouteChange::Upsert {
                    spec: Box::new(spec_v2.clone()),
                    create_if_missing: false,
                    rebind_transport: true,
                },
            )
        })
        .unwrap();
        assert!(changed);
    })
    .await;
    assert_eq!(
        snapshot_handle.read().unwrap().routes[&provider_id]
            .upstream_url
            .as_deref(),
        Ok("https://plugin-v1.example/v1/responses"),
        "存在后台 worker 时不得提前覆盖 LocalRouter，必须保留旧快照供失败回滚"
    );

    // 模拟渲染器不可达（空 websocket_url），释放锁后后台应用失败并应把 LocalRouter 回滚回 v1。
    drop(lifecycle_guard);
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let status = crate::commands::config_apply::status(&state);
            if status["status"] != "pending" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        snapshot_handle.read().unwrap().routes[&provider_id]
            .upstream_url
            .as_deref(),
        Ok("https://plugin-v1.example/v1/responses"),
        "渲染器刷新失败后必须回滚到变更前的 v1 路由快照"
    );
}

#[test]
fn changing_olem_source_only_requires_restart_when_enabled() {
    let mut managed = CodeyConfig::default();
    let mut local = CodeyConfig {
        olem_local: Some(crate::config::LocalOlem {
            path: "test/olem".into(),
            version: "0.1.14".into(),
            sha256: "sample".into(),
        }),
        ..managed.clone()
    };
    assert!(!config_requires_restart_with_route_status(
        false, &managed, &local
    ));
    local.olem_enabled = true;
    managed.olem_enabled = true;
    assert!(config_requires_restart_with_route_status(
        false, &managed, &local
    ));
    assert!(config_requires_restart_with_route_status(
        false, &local, &managed
    ));
    let mut replaced = local.clone();
    replaced.olem_local.as_mut().unwrap().sha256 = "updated".into();
    assert!(config_requires_restart_with_route_status(
        false, &local, &replaced
    ));
    assert!(!config_requires_restart_with_route_status(
        false, &local, &local
    ));
}

#[test]
fn unavailable_olem_does_not_request_repeated_restarts_or_assume_an_input_relay() {
    let requested = CodeyConfig {
        local_router_enabled: false,
        olem_enabled: true,
        misc_model: String::new(),
        ..Default::default()
    };
    let mut current = requested.clone();
    assert!(!config_requires_restart_with_catalog_status(
        false, &requested, &current, false, true
    ));
    current.misc_model = "other".into();
    assert!(config_requires_restart_with_catalog_status(
        false, &requested, &current, false, true
    ));
    assert!(!config_requires_restart_with_catalog_status(
        false, &requested, &current, true, true
    ));
    current.misc_model.clear();
    current.olem_enabled = false;
    assert!(config_requires_restart_with_catalog_status(
        false, &requested, &current, true, true
    ));
    assert!(config_requires_restart_with_catalog_status(
        false, &current, &requested, false, true
    ));
}
