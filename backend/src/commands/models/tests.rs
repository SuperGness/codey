use super::*;

#[test]
#[ignore = "测量一万条声明的模型保存路径，不写配置"]
fn large_model_settings_latency() {
    use crate::config::{ModelContextConfig, ModelReasoningEffort};
    let models: Vec<_> = (0..10_000)
        .map(|id| format!("Vendor/model-{id:05}"))
        .collect();
    let contexts = models
        .iter()
        .map(|name| {
            (
                name.to_ascii_lowercase(),
                ModelContextConfig {
                    context_window_tokens: 128_000,
                    reserve_output_tokens: None,
                    auto_compact_token_limit: None,
                },
            )
        })
        .collect();
    let efforts = models
        .iter()
        .map(|name| {
            (
                name.to_ascii_uppercase(),
                vec![ModelReasoningEffort {
                    level: "high".into(),
                    value: "high".into(),
                }],
            )
        })
        .collect();
    let mut samples = Vec::new();
    for _ in 0..6 {
        let mut config = CodeyConfig::default();
        let begin = std::time::Instant::now();
        set_model_contexts(&mut config, "route", Some(&contexts), &models).unwrap();
        set_model_reasoning_efforts(&mut config, "route", Some(&efforts), &models).unwrap();
        samples.push(begin.elapsed());
        assert!(
            config.model_context_by_provider["route"]
                .keys()
                .eq(models.iter())
        );
        assert!(
            config.model_reasoning_efforts_by_provider["route"]
                .keys()
                .eq(models.iter())
        );
    }
    samples[1..].sort();
    println!("model_settings rows=10000 median={:?}", samples[3]);
}

#[test]
fn plugin_reasoning_limits_preserve_capabilities_and_reject_unsupported_settings() {
    use crate::config::ModelReasoningEffort;
    let mut config = CodeyConfig::default();
    let profile = &mut config.profiles[0];
    profile.plugin_owner_id = Some("dev.reasoning".into());
    profile.plugin_route_spec = Some(
        serde_json::from_value(json!({
            "name": "PPT Bridge",
            "baseUrl": "https://example.test/v1",
            "upstreamProtocol": "openaiResponses",
            "models": ["demo"],
            "headers": {},
            "modelReasoningEfforts": { "demo": ["low", "medium", "high", "xhigh"] }
        }))
        .unwrap(),
    );
    let provider_id = profile.provider_id().to_string();
    let available = vec!["demo".to_string()];
    for (level, value) in [
        ("max", "max"),
        ("ultra", "ultra"),
        ("persistent", "persistent"),
        ("xhigh", "ultra"),
        ("xhigh", "persistent"),
        ("high", "max"),
    ] {
        let requested = BTreeMap::from([(
            "DEMO".into(),
            vec![ModelReasoningEffort {
                level: level.into(),
                value: value.into(),
            }],
        )]);
        let before = config.clone();
        assert!(
            set_model_reasoning_efforts(&mut config, &provider_id, Some(&requested), &available)
                .is_err()
        );
        assert_eq!(config, before);
    }
    let high = vec![ModelReasoningEffort {
        level: "high".into(),
        value: "high".into(),
    }];
    let requested = BTreeMap::from([("demo".into(), high.clone())]);
    set_model_reasoning_efforts(&mut config, &provider_id, Some(&requested), &available).unwrap();
    assert_eq!(
        config.model_reasoning_efforts_for_provider(&provider_id)["demo"],
        high
    );
    let public = serde_json::to_value(redacted_config(&config)).unwrap();
    assert_eq!(
        public["profiles"][0]["pluginRouteSpec"]["modelReasoningEfforts"]["demo"],
        json!(["low", "medium", "high", "xhigh"])
    );
    set_model_reasoning_efforts(
        &mut config,
        &provider_id,
        Some(&BTreeMap::new()),
        &available,
    )
    .unwrap();
    assert_eq!(
        config.model_reasoning_efforts_for_provider(&provider_id)["demo"].len(),
        4
    );
    let home = tempfile::tempdir().unwrap();
    model_catalog::write_test_runtime_catalog(
        home.path(),
        json!({
            "models": [{
                "slug": "demo", "display_name": "demo", "default_reasoning_level": "ultra",
                "base_instructions": "demo instructions",
                "supported_reasoning_levels": [
                    {"effort": "low"}, {"effort": "medium"}, {"effort": "high"},
                    {"effort": "xhigh"}, {"effort": "max"}, {"effort": "ultra"}
                ]
            }]
        }),
        true,
    );
    config
        .selected_models_by_provider
        .insert(provider_id.clone(), available.clone());
    config
        .upstream_models_by_provider
        .insert(provider_id.clone(), available.clone());
    let state = current_model_state_at(&config, home.path()).unwrap();
    let model = state
        .third_party_model_metadata
        .iter()
        .find(|entry| entry.slug == "demo")
        .unwrap();
    assert_eq!(
        model.supported_reasoning_efforts,
        ["low", "medium", "high", "xhigh"]
    );
    config.subagent_model = "demo".into();
    config.subagent_reasoning_effort = "ultra".into();
    crate::subagent_policy::reconcile_for_current_provider(&mut config, home.path(), false);
    assert!(
        ["low", "medium", "high", "xhigh"].contains(&config.subagent_reasoning_effort.as_str())
    );
    // 普通线路保持原有能力，未来明确声明更高档位的插件也可使用。
    let ultra = BTreeMap::from([(
        "demo".into(),
        vec![ModelReasoningEffort {
            level: "ultra".into(),
            value: "ultra".into(),
        }],
    )]);
    config.profiles[0]
        .plugin_route_spec
        .as_mut()
        .unwrap()
        .model_reasoning_efforts
        .get_mut("demo")
        .unwrap()
        .push("ultra".into());
    set_model_reasoning_efforts(&mut config, &provider_id, Some(&ultra), &available).unwrap();
    config.profiles[0].plugin_route_spec = None;
    config.profiles[0].plugin_owner_id = None;
    set_model_reasoning_efforts(&mut config, &provider_id, Some(&ultra), &available).unwrap();
    let persistent = BTreeMap::from([(
        "demo".into(),
        vec![ModelReasoningEffort {
            level: "persistent".into(),
            value: "persistent".into(),
        }],
    )]);
    set_model_reasoning_efforts(&mut config, &provider_id, Some(&persistent), &available).unwrap();
}

#[test]
fn model_context_policy_validates_budgets_membership_and_restart() {
    use crate::config::ModelContextConfig;
    let policy = ModelContextConfig {
        context_window_tokens: 100_000,
        auto_compact_token_limit: Some(80_000),
        reserve_output_tokens: Some(12_345),
    };
    assert!(policy.validate().is_ok());
    for invalid in [
        ModelContextConfig {
            context_window_tokens: 0,
            ..policy.clone()
        },
        ModelContextConfig {
            context_window_tokens: 10_000_001,
            ..policy.clone()
        },
        ModelContextConfig {
            reserve_output_tokens: Some(100_000),
            ..policy.clone()
        },
        ModelContextConfig {
            reserve_output_tokens: Some(0),
            ..policy.clone()
        },
        ModelContextConfig {
            auto_compact_token_limit: Some(0),
            ..policy.clone()
        },
        ModelContextConfig {
            auto_compact_token_limit: Some(87_001),
            ..policy.clone()
        },
    ] {
        assert!(invalid.validate().is_err());
    }
    let mut config = CodeyConfig::default();
    let before = config.clone();
    let requested = BTreeMap::from([("model".into(), policy.clone())]);
    assert!(set_model_contexts(&mut config, "route", Some(&requested), &[]).is_err());
    assert_eq!(config, before);
    set_model_contexts(&mut config, "route", Some(&requested), &["Model".into()]).unwrap();
    assert_eq!(config.model_context("route", "MODEL"), Some(&policy));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &before, &config
    ));
    let mut native_before = before.clone();
    native_before.local_router_enabled = false;
    let mut native_after = config.clone();
    native_after.local_router_enabled = false;
    assert!(!runtime_supports_current_routes_for_hot_reload(
        &native_before,
        &native_after
    ));
    let encoded = serde_json::to_value(&config).unwrap();
    assert_eq!(
        encoded["modelContextByProvider"]["route"]["Model"]["contextWindowTokens"],
        100_000
    );
    config.retain_model_contexts("route", &[]);
    assert!(config.model_context_by_provider["route"].is_empty());
    config.local_router_enabled = false;
    assert!(set_model_contexts(&mut config, "route", Some(&requested), &["Model".into()]).is_err());
    assert!(set_model_contexts(&mut config, "route", Some(&BTreeMap::new()), &[]).is_ok());
}

#[test]
fn official_context_budgets_remain_route_scoped_and_support_reset() {
    use crate::config::{AUTH_MODE_OFFICIAL_ACCOUNT, ModelContextConfig};
    let model = "gpt-5.6-sol";
    let profiles = ["a", "b"].map(|id| {
        let mut profile = ProviderProfile::new(id);
        profile.id = format!("account-{id}");
        profile.source_provider_id = Some(format!("provider-{id}"));
        profile.auth_mode = AUTH_MODE_OFFICIAL_ACCOUNT.into();
        profile.official_account = true;
        profile.official_account_id = Some(id.into());
        profile
    });
    let mut config = CodeyConfig {
        local_router_enabled: true,
        active_profile_id: profiles[0].id.clone(),
        profiles: profiles.to_vec(),
        upstream_models_by_provider: ["provider-a", "provider-b"]
            .map(|provider| (provider.into(), vec![model.into()]))
            .into(),
        ..CodeyConfig::default()
    };
    let first = ModelContextConfig {
        context_window_tokens: 128_000,
        auto_compact_token_limit: Some(100_000),
        reserve_output_tokens: Some(16_000),
    };
    let second = ModelContextConfig {
        context_window_tokens: 64_000,
        auto_compact_token_limit: Some(50_000),
        reserve_output_tokens: Some(8_000),
    };
    for (provider, policy) in [("provider-a", &first), ("provider-b", &second)] {
        set_model_contexts(
            &mut config,
            provider,
            Some(&BTreeMap::from([(model.to_uppercase(), policy.clone())])),
            &[model.into()],
        )
        .unwrap();
    }
    config = config.normalize();
    assert_eq!(config.model_context("provider-a", model), Some(&first));
    assert_eq!(config.model_context("provider-b", model), Some(&second));
    let runtime = config.runtime_model_contexts();
    assert_eq!(runtime.len(), 2);
    assert_eq!(config.runtime_enabled_model_contexts(), runtime);
    assert_eq!(
        runtime[&local_router::model_alias("provider-a", model)],
        first
    );
    assert_eq!(
        runtime[&local_router::model_alias("provider-b", model)],
        second
    );

    let saved = config.model_context_by_provider.clone();
    set_model_contexts(&mut config, "provider-a", None, &[model.into()]).unwrap();
    assert_eq!(config.model_context_by_provider, saved);
    let invalid = BTreeMap::from([("unknown-model".into(), first.clone())]);
    assert!(
        set_model_contexts(&mut config, "provider-a", Some(&invalid), &[model.into()]).is_err()
    );
    assert_eq!(config.model_context_by_provider, saved);

    config.profiles[1].enabled = false;
    assert_eq!(config.runtime_enabled_model_contexts().len(), 1);
    assert_eq!(
        config.runtime_model_contexts(),
        BTreeMap::from([(model.into(), first)])
    );
    set_model_contexts(
        &mut config,
        "provider-a",
        Some(&BTreeMap::new()),
        &[model.into()],
    )
    .unwrap();
    assert!(config.runtime_model_contexts().is_empty());
    assert_eq!(config.model_context("provider-b", model), Some(&second));
}

#[test]
fn reasoning_effort_declaration_validates_membership_and_sync_preserves_intersection() {
    use crate::config::ModelReasoningEffort;
    let home = tempfile::tempdir().unwrap();
    let route = configured_route("route", Some("kept"));
    let mut config = CodeyConfig {
        profiles: vec![route],
        active_profile_id: "route".into(),
        ..CodeyConfig::default()
    };
    let available = vec!["kept".into(), "removed".into()];
    let declared = BTreeMap::from([(
        "kept".to_string(),
        vec![
            ModelReasoningEffort {
                level: "low".into(),
                value: "low".into(),
            },
            ModelReasoningEffort {
                level: "high".into(),
                value: "reasoning-high".into(),
            },
        ],
    )]);
    set_model_reasoning_efforts(&mut config, "route", Some(&declared), &available).unwrap();
    assert_eq!(
        config.model_reasoning_efforts_by_provider["route"]["kept"].len(),
        2
    );
    assert!(
        set_model_reasoning_efforts(
            &mut config,
            "route",
            Some(&BTreeMap::from([(
                "unknown".to_string(),
                vec![ModelReasoningEffort {
                    level: "low".into(),
                    value: "low".into(),
                }],
            )])),
            &available,
        )
        .is_err()
    );
    assert!(
        set_model_reasoning_efforts(
            &mut config,
            "route",
            Some(&BTreeMap::from([(
                "kept".to_string(),
                vec![ModelReasoningEffort {
                    level: "weird".into(),
                    value: "low".into(),
                }],
            )])),
            &available,
        )
        .is_err()
    );
    let config = config_with_provider_model_sync(
        &config,
        "route",
        vec!["kept".into(), "new".into()],
        home.path(),
    );
    assert_eq!(
        config.model_reasoning_efforts_by_provider["route"]["kept"]
            .iter()
            .map(|effort| effort.level.as_str())
            .collect::<Vec<_>>(),
        ["low", "high"]
    );
}

#[test]
fn disabled_route_is_absent_from_renderer_catalog() {
    let mut route = configured_route("route", Some("model"));
    route.enabled = false;
    let config = CodeyConfig {
        profiles: vec![route],
        selected_models_by_provider: BTreeMap::from([("route".into(), vec!["model".into()])]),
        ..CodeyConfig::default()
    };
    assert!(renderer_route_model_catalog(&config, &Default::default()).is_empty());
    assert_eq!(current_model_state(&config).unwrap(), Default::default());
}

#[test]
fn model_state_fallback_reads_the_enabled_routes_models() {
    let mut disabled = configured_route("disabled", Some("old-model"));
    disabled.enabled = false;
    let enabled = configured_route("enabled", Some("live-model"));
    let config = CodeyConfig {
        active_profile_id: disabled.id.clone(),
        profiles: vec![disabled, enabled],
        selected_models_by_provider: BTreeMap::from([
            ("disabled".into(), vec!["old-model".into()]),
            ("enabled".into(), vec!["live-model".into()]),
        ]),
        upstream_models_by_provider: BTreeMap::from([
            ("disabled".into(), vec!["old-model".into()]),
            ("enabled".into(), vec!["live-model".into()]),
        ]),
        ..CodeyConfig::default()
    };

    let state = current_model_state(&config).unwrap();

    assert_eq!(state.third_party_models, ["live-model"]);
    assert_eq!(state.upstream_models, ["live-model"]);
}

fn configured_route(id: &str, model: Option<&str>) -> ProviderProfile {
    let mut profile = ProviderProfile::new(id);
    profile.id = id.to_string();
    profile.base_url = format!("https://{id}.example/v1");
    profile.api_key = format!("{id}-key");
    profile.api_key_configured = true;
    if model.is_none() {
        profile.name = format!("{id}-without-models");
    }
    profile.normalize();
    profile
}

#[test]
fn native_model_state_and_subagent_defaults_follow_only_the_current_provider() {
    let home = tempfile::tempdir().unwrap();
    let route_a = configured_route("route-a", Some("model-a"));
    let route_b = configured_route("route-b", Some("model-b"));
    let mut config = CodeyConfig {
        local_router_enabled: false,
        active_profile_id: route_b.id.clone(),
        profiles: vec![route_a, route_b],
        selected_models_by_provider: BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        upstream_models_by_provider: BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        subagent_model: "route-b/model-b".into(),
        subagent_roles: crate::config::uniform_subagent_roles("route-b/model-b", "high"),
        ..CodeyConfig::default()
    }
    .normalize();
    let provider = codex_provider::CurrentProvider {
        id: "route-a".into(),
        name: "Current route".into(),
        official: false,
        supports_remote_compaction: false,
        base_url: "https://route-a.example/v1".into(),
    };

    let state = native_model_state_for_provider(&config, &provider, home.path()).unwrap();

    assert_eq!(state.third_party_models, ["model-a"]);
    assert_eq!(state.upstream_models, ["model-a"]);
    assert!(
        !state
            .third_party_models
            .iter()
            .any(|model| model == "model-b")
    );

    reconcile_subagent_models_for_mode(&mut config, &state);
    assert_eq!(config.subagent_model, "model-a");
    assert!(
        config
            .subagent_roles
            .values()
            .all(|selection| selection.model == "model-a")
    );
}

#[test]
fn disabled_native_provider_returns_an_explicit_empty_renderer_catalog() {
    let home = tempfile::tempdir().unwrap();
    let mut route = configured_route("route-a", Some("model-a"));
    route.enabled = false;
    let provider = codex_provider::CurrentProvider {
        id: route.id.clone(),
        name: route.name.clone(),
        official: false,
        supports_remote_compaction: false,
        base_url: route.base_url.clone(),
    };
    let config = CodeyConfig {
        local_router_enabled: false,
        profiles: vec![route],
        selected_models_by_provider: BTreeMap::from([(
            provider.id.clone(),
            vec!["model-a".into()],
        )]),
        ..CodeyConfig::default()
    };

    let state = native_model_state_for_provider(&config, &provider, home.path()).unwrap();
    assert_eq!(state, Default::default());

    let current_provider = codex_provider::current_provider(codex_home()).unwrap();
    let mut renderer_config = config;
    renderer_config.profiles[0].id = current_provider.id;
    let catalog = renderer_model_catalog_value(&renderer_config, &state);
    assert_eq!(catalog["status"], "ok");
    assert_eq!(catalog["clear_models"], true);
    assert_eq!(catalog["models"], json!([]));
}

#[test]
fn native_model_selection_updates_current_provider_models_without_route_edits() {
    let home = tempfile::tempdir().unwrap();
    let route = configured_route("route-a", None);
    let provider = codex_provider::CurrentProvider {
        id: "route-a".into(),
        name: "Current route".into(),
        official: false,
        supports_remote_compaction: false,
        base_url: route.base_url.clone(),
    };
    let config = CodeyConfig {
        local_router_enabled: false,
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        upstream_models_by_provider: BTreeMap::from([(
            "route-a".into(),
            vec!["model-a".into(), "model-b".into()],
        )]),
        subagent_model: "route-a/model-a".into(),
        subagent_roles: crate::config::uniform_subagent_roles("route-a/model-a", "high"),
        ..CodeyConfig::default()
    }
    .normalize();

    let mut selected =
        config_with_native_selected_models(&config, &provider, &[], &["model-b".into()], &[], &[])
            .unwrap();
    let state = native_model_state_for_provider(&selected, &provider, home.path()).unwrap();
    reconcile_subagent_models_for_mode(&mut selected, &state);
    selected = selected.normalize();

    assert_eq!(selected.profiles, config.profiles);
    assert_eq!(
        selected.upstream_models_by_provider["route-a"],
        ["model-a", "model-b"]
    );
    assert_eq!(selected.selected_models_by_provider["route-a"], ["model-b"]);
    assert_eq!(state.third_party_models, ["model-b"]);
    assert_eq!(selected.subagent_model, "model-b");
}

#[test]
fn official_sync_replaces_availability_without_reselecting_unchecked_models() {
    let home = tempfile::tempdir().unwrap();
    let provider = codex_provider::CurrentProvider {
        id: "openai".into(),
        name: "OpenAI".into(),
        official: true,
        supports_remote_compaction: true,
        base_url: String::new(),
    };
    let mut config = CodeyConfig {
        local_router_enabled: false,
        ..CodeyConfig::default()
    };
    let initial = model_catalog::default_official_model_slugs();
    let new_model = "gpt-6.3-astra".to_string();
    let mut available = initial.clone();
    available.push(new_model.clone());
    let entries = available
        .iter()
        .map(|slug| {
            json!({
                "slug": slug, "description": slug, "base_instructions": "fixture"
            })
        })
        .collect::<Vec<_>>();
    model_catalog::merge_account_runtime_models(home.path(), &entries, "").unwrap();
    update_official_model_list(&mut config, "openai", initial.clone());
    update_official_model_list(&mut config, "openai", available.clone());
    let state = native_model_state_for_provider(&config, &provider, home.path()).unwrap();
    assert_eq!(state.official_model_ids, available);
    assert_eq!(config.selected_models_by_provider["openai"], initial);
    assert!(
        !state
            .official_models
            .iter()
            .find(|m| m.slug == new_model)
            .unwrap()
            .supported
    );
    let mut saved = config_with_native_selected_models(
        &config,
        &provider,
        std::slice::from_ref(&new_model),
        &[],
        &[],
        &[],
    )
    .unwrap();
    update_official_model_list(&mut saved, "openai", vec![new_model.clone()]);
    let state = native_model_state_for_provider(&saved, &provider, home.path()).unwrap();
    assert_eq!(state.official_model_ids, [new_model]);
    assert_eq!(
        renderer_model_catalog_value(&saved, &state)["models"],
        json!(["gpt-6.3-astra"])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_official_sync_reads_the_current_login_on_every_request() {
    use std::os::unix::fs::PermissionsExt;
    use std::{fs, process::Command};

    // codex_home 在进程内只初始化一次，子进程隔离测试目录和模拟的 CLI。
    const CHILD: &str = "CODEY_NATIVE_SYNC_TEST_HOME";
    let Some(test_home) = std::env::var_os(CHILD) else {
        let home = tempfile::tempdir().unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::models::tests::native_official_sync_reads_the_current_login_on_every_request",
                "--nocapture",
            ])
            .env(CHILD, home.path())
            .env("CODEX_HOME", home.path())
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(home.path().join("codey.json").is_file());
        return;
    };
    let home = codex_home();
    assert_eq!(home, std::path::Path::new(&test_home));
    fs::write(
        home.join("config.toml"),
        "cli_auth_credentials_store = 'file'\n",
    )
    .unwrap();
    let cli = home.join("codex");
    fs::write(
        &cli,
        r#"#!/bin/sh
case "$*" in
  'debug models') cat "$CODEX_HOME/current.json" ;;
  'debug models --bundled') cat "$CODEX_HOME/bundled.json" ;;
  *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let store = crate::config::ConfigStore::new(home.join("codey.json"));
    let state = Arc::new(AppState::with_store(store.clone()));
    {
        let mut config = state.config.write().await;
        config.local_router_enabled = false;
        config.codex_app_path = cli.to_string_lossy().into_owned();
    }
    let catalog = |ids: &[&str]| {
        let models = ids
            .iter()
            .map(|slug| json!({"slug": slug, "description": slug, "base_instructions": "test"}))
            .collect::<Vec<_>>();
        serde_json::to_vec(&json!({"models": models})).unwrap()
    };
    let current = home.join("current.json");
    fs::write(home.join("bundled.json"), catalog(&["bundled-only"])).unwrap();
    fs::write(&current, catalog(&["gpt-6.2-astra"])).unwrap();
    sync_current_provider_command(&state).await.unwrap();
    let expanded = ["gpt-6.2-astra", "gpt-6.3-astra"];
    fs::write(&current, catalog(&expanded)).unwrap();
    let response = sync_current_provider_command(&state).await.unwrap();
    assert_eq!(response["modelState"]["officialModelIds"], json!(expanded));
    let saved = store.load().unwrap();
    assert_eq!(saved.upstream_models_by_provider["openai"], expanded);
    assert_eq!(
        saved.selected_models_by_provider["openai"],
        ["gpt-6.2-astra"]
    );
    fs::remove_file(current).unwrap();
    let error = sync_current_provider_command(&state).await.unwrap_err();
    assert!(error.contains("读取当前 Codex 账号模型失败"), "{error}");
    assert_eq!(store.load().unwrap(), saved);
}

#[test]
fn native_official_model_selection_keeps_selection_official_only() {
    let provider = codex_provider::CurrentProvider {
        id: "openai".into(),
        name: "OpenAI".into(),
        official: true,
        supports_remote_compaction: true,
        base_url: String::new(),
    };
    let config = CodeyConfig {
        local_router_enabled: false,
        ..CodeyConfig::default()
    }
    .normalize();

    let selected = config_with_native_selected_models(
        &config,
        &provider,
        &["gpt-5.6-sol".into()],
        &[],
        &[],
        &[],
    )
    .unwrap();

    assert_eq!(
        selected.selected_models_by_provider["openai"],
        ["gpt-5.6-sol"]
    );
    let home = tempfile::tempdir().unwrap();
    let model_state = native_model_state_for_provider(&selected, &provider, home.path()).unwrap();
    let catalog = renderer_model_catalog_value(&selected, &model_state);
    assert_eq!(catalog["native_selection_only"], true);
    assert_eq!(catalog["models"], json!(["gpt-5.6-sol"]));
    assert!(catalog.get("model_provider").is_none());
    assert!(
        catalog["model_metadata"][0]
            .get("route_provider_id")
            .is_none()
    );
    assert!(
        config_with_native_selected_models(
            &config,
            &provider,
            &["gpt-5.6-sol".into()],
            &["custom-model".into()],
            &[],
            &[],
        )
        .unwrap_err()
        .contains("官方线路不支持添加第三方模型")
    );
}

#[test]
fn native_renderer_catalog_and_hot_reload_do_not_require_local_routes() {
    let config = CodeyConfig {
        local_router_enabled: false,
        ..CodeyConfig::default()
    };
    let model_state = model_catalog::ModelSelectionState {
        third_party_models: vec![
            " CODEX-AUTO-REVIEW ".into(),
            "org/model-a".into(),
            "org/model-b".into(),
        ],
        upstream_models: vec!["org/model-a".into(), "unchecked-model".into()],
        default_model: "org/model-a".into(),
        ..Default::default()
    };
    let catalog = renderer_model_catalog_value(&config, &model_state);
    assert_eq!(catalog["models"], json!(["org/model-a", "org/model-b"]));
    assert_eq!(catalog["default_model"], "org/model-a");
    assert!(catalog["model_metadata"][0].get("provider_id").is_none());
    assert!(runtime_supports_current_routes_for_hot_reload(
        &config, &config
    ));
    let enabled = CodeyConfig {
        local_router_enabled: true,
        ..config.clone()
    };
    assert!(!runtime_supports_current_routes_for_hot_reload(
        &enabled, &config
    ));
    assert!(!runtime_supports_current_routes_for_hot_reload(
        &config, &enabled
    ));
}

#[test]
fn native_third_party_gpt_selection_keeps_raw_ids_and_does_not_restore_unchecked_models() {
    let home = tempfile::tempdir().unwrap();
    let provider = codex_provider::CurrentProvider {
        id: "external-provider".into(),
        name: "Native provider".into(),
        official: false,
        supports_remote_compaction: false,
        base_url: "https://example.invalid/v1".into(),
    };
    let mut config = CodeyConfig {
        local_router_enabled: false,
        ..CodeyConfig::default()
    }
    .normalize();
    config.upstream_models_by_provider.insert(
        provider.id.clone(),
        vec!["gpt-5.5".into(), "claude-sonnet-4-5".into()],
    );
    let selected =
        config_with_native_selected_models(&config, &provider, &[], &["gpt-5.5".into()], &[], &[])
            .unwrap();
    let state = native_model_state_for_provider(&selected, &provider, home.path()).unwrap();
    assert_eq!(selected.profiles, config.profiles);
    assert_eq!(
        selected.selected_models_by_provider[&provider.id],
        ["gpt-5.5"]
    );
    assert_eq!(state.third_party_models, ["gpt-5.5"]);
    assert_eq!(state.upstream_models, ["gpt-5.5", "claude-sonnet-4-5"]);
    assert!(state.official_models.is_empty());
}

#[test]
fn native_model_conversion_uses_synced_upstream_models_without_enabled_targets() {
    let route = configured_route("route-a", None);
    let config = CodeyConfig {
        local_router_enabled: false,
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        upstream_models_by_provider: BTreeMap::from([(
            "route-a".into(),
            vec!["vendor/model".into()],
        )]),
        ..CodeyConfig::default()
    };

    assert_eq!(
        native_upstream_model(&config, "route-a/vendor/model"),
        "vendor/model"
    );
}

#[test]
fn native_model_conversion_preserves_known_raw_ids_and_expands_aliases_only_once() {
    let config = CodeyConfig {
        local_router_enabled: false,
        profiles: vec![
            configured_route("route-a", None),
            configured_route("route-b", None),
        ],
        selected_models_by_provider: BTreeMap::from([
            ("route-a".into(), vec!["Vendor/Model".into()]),
            ("route-b".into(), vec!["route-a/Vendor/Model".into()]),
        ]),
        model_alias_history: BTreeMap::from([("vendor/model".into(), "Model".into())]),
        ..CodeyConfig::default()
    };
    for (input, expected) in [
        (" ROUTE-A/vendor/model ", "route-a/Vendor/Model"),
        ("route-b/route-a/vendor/model", "route-a/Vendor/Model"),
        ("vendor/model", "Vendor/Model"),
        ("unknown/Vendor/Model", "unknown/Vendor/Model"),
    ] {
        assert_eq!(native_upstream_model(&config, input), expected, "{input}");
    }
}

#[test]
fn deleted_route_aliases_survive_native_catalog_and_model_conversion() {
    let config = CodeyConfig {
        local_router_enabled: false,
        model_alias_history: BTreeMap::from([(
            "deleted/vendor/model".into(),
            "vendor/model".into(),
        )]),
        selected_models_by_provider: BTreeMap::from([(
            "native".into(),
            vec!["codey/raw-model".into()],
        )]),
        ..CodeyConfig::default()
    };
    for (input, expected) in [
        ("deleted/vendor/model", "vendor/model"),
        ("CODEY/vendor/model", "CODEY/vendor/model"),
        ("codey/raw-model", "codey/raw-model"),
        ("vendor/model", "vendor/model"),
        ("unknown/vendor/model", "unknown/vendor/model"),
    ] {
        assert_eq!(native_upstream_model(&config, input), expected);
    }
    let catalog =
        renderer_model_catalog_value(&config, &model_catalog::ModelSelectionState::default());
    assert_eq!(
        catalog["legacy_model_aliases"]["deleted/vendor/model"],
        "vendor/model"
    );
}

#[test]
fn route_mutations_reject_a_stale_settings_revision() {
    let config = CodeyConfig {
        settings_revision: 9,
        ..CodeyConfig::default()
    };

    assert!(ensure_route_revision(&config, 9).is_ok());
    assert!(
        ensure_route_revision(&config, 8)
            .unwrap_err()
            .contains("重新载入")
    );
}

#[test]
fn route_toggle_preserves_settings_and_updates_default_without_reordering() {
    let mut route_a = configured_route("route-a", Some("model-a"));
    route_a.short_name = "A".into();
    let mut route_b = configured_route("route-b", Some("model-b"));
    route_b.short_name = "B".into();
    let previous = CodeyConfig {
        settings_revision: 7,
        active_profile_id: "route-b".into(),
        profiles: vec![route_a, route_b],
        selected_models_by_provider: BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        default_model: "route-b/model-b".into(),
        ..CodeyConfig::default()
    }
    .normalize();
    let disabled = config_after_route_enabled_change(&previous, "route-b", false, 7).unwrap();
    assert_eq!(disabled.settings_revision, 8);
    assert_eq!(disabled.active_profile_id, "route-a");
    assert_eq!(disabled.default_model, "route-a/model-a");
    assert_eq!(
        disabled.selected_models_by_provider,
        previous.selected_models_by_provider
    );
    assert_eq!(disabled.webhook, previous.webhook);
    assert_eq!(disabled.profiles[0], previous.profiles[0]);
    let mut expected = previous.profiles[1].clone();
    expected.enabled = false;
    assert_eq!(disabled.profiles[1], expected);
    let enabled = config_after_route_enabled_change(&disabled, "route-b", true, 8).unwrap();
    assert_eq!(enabled.profiles, previous.profiles);
    assert_eq!(enabled.default_model, "route-a/model-a");
    assert!(previous.profiles[1].enabled);
    let all_disabled = config_after_route_enabled_change(&disabled, "route-a", false, 8).unwrap();
    assert!(all_disabled.profiles.iter().all(|profile| !profile.enabled));
}

#[test]
fn reordering_route_models_keeps_membership_and_rejects_partial_or_foreign_lists() {
    let previous = CodeyConfig {
        settings_revision: 4,
        profiles: vec![configured_route("route", Some("model-a"))],
        selected_models_by_provider: BTreeMap::from([(
            "route".into(),
            vec!["model-a".into(), "model-b".into()],
        )]),
        declared_official_models_by_provider: BTreeMap::from([(
            "route".into(),
            vec!["gpt-5.5".into()],
        )]),
        default_model: "route/model-b".into(),
        ..CodeyConfig::default()
    }
    .normalize();
    assert_eq!(
        previous.enabled_route_models("route"),
        ["model-a", "model-b", "gpt-5.5"]
    );

    let reordered = config_with_reordered_route_models(
        &previous,
        "route",
        &["GPT-5.5".into(), " model-b ".into(), "model-a".into()],
        4,
    )
    .unwrap();
    assert_eq!(reordered.settings_revision, 5);
    assert_eq!(
        reordered.enabled_route_models("route"),
        ["gpt-5.5", "model-b", "model-a"]
    );
    assert_eq!(reordered.default_model, "route/model-b");
    assert_eq!(reordered.profiles, previous.profiles);
    assert_eq!(
        reordered.upstream_models_by_provider,
        previous.upstream_models_by_provider
    );

    let complete = ["model-b".to_string(), "model-a".into(), "gpt-5.5".into()];
    assert!(
        config_with_reordered_route_models(&previous, "route", &complete[..2], 4)
            .unwrap_err()
            .contains("已变化")
    );
    let mut foreign = complete.to_vec();
    foreign.push("other".into());
    assert!(
        config_with_reordered_route_models(&previous, "route", &foreign, 4)
            .unwrap_err()
            .contains("不属于")
    );
    assert!(
        config_with_reordered_route_models(&previous, "route", &complete, 3)
            .unwrap_err()
            .contains("重新载入")
    );
    assert!(
        config_with_reordered_route_models(&previous, "missing", &complete, 4)
            .unwrap_err()
            .contains("找不到")
    );
    let mut read_only = previous.clone();
    read_only.local_router_enabled = false;
    assert!(
        config_with_reordered_route_models(&read_only, "route", &complete, 4)
            .unwrap_err()
            .contains("只读")
    );
}

#[test]
fn reordering_official_route_models_follows_the_requested_order() {
    let mut route = configured_route("official", Some("gpt-5.6-sol"));
    route.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    route.source_provider_id = Some("openai".into());
    route.official_account_id = Some("stored-account".into());
    let previous = CodeyConfig {
        settings_revision: 2,
        profiles: vec![route],
        selected_models_by_provider: BTreeMap::from([(
            "openai".into(),
            vec!["gpt-5.6-sol".into(), "gpt-5.6-luna".into()],
        )]),
        ..CodeyConfig::default()
    }
    .normalize();
    assert!(previous.official_route_usable(&previous.profiles[0]));

    let reordered = config_with_reordered_route_models(
        &previous,
        "official",
        &["gpt-5.6-luna".into(), "gpt-5.6-sol".into()],
        2,
    )
    .unwrap();
    assert_eq!(reordered.settings_revision, 3);
    assert_eq!(
        reordered.enabled_official_route_models("openai"),
        ["gpt-5.6-luna", "gpt-5.6-sol"]
    );
    assert_eq!(
        reordered.runtime_catalog_models().1,
        ["gpt-5.6-luna", "gpt-5.6-sol"]
    );
}

#[test]
fn official_model_selection_keeps_the_requested_order_and_catalog_spelling() {
    let catalog = vec![
        "gpt-6-astra".to_string(),
        "gpt-5.6-sol".to_string(),
        "gpt-5.6-luna".to_string(),
    ];
    assert_eq!(
        ordered_official_selection(
            &catalog,
            &[
                "GPT-5.6-Luna".into(),
                " gpt-6-astra ".into(),
                "gpt-5.6-luna".into()
            ]
        )
        .unwrap(),
        ["gpt-5.6-luna", "gpt-6-astra"]
    );
    assert!(
        ordered_official_selection(&catalog, &["gpt-4".into()])
            .unwrap_err()
            .contains("不在官方模型列表中")
    );
    assert!(
        ordered_official_selection(&catalog, &[" ".into()])
            .unwrap_err()
            .contains("至少需要保留一个模型")
    );
}

#[test]
fn route_toggle_rejects_stale_read_only_missing_and_unavailable_official_routes() {
    let mut config = CodeyConfig {
        settings_revision: 3,
        profiles: vec![configured_route("route", Some("model"))],
        ..CodeyConfig::default()
    }
    .normalize();
    assert!(
        config_after_route_enabled_change(&config, "route", false, 2)
            .unwrap_err()
            .contains("重新载入")
    );
    assert!(
        config_after_route_enabled_change(&config, "missing", false, 3)
            .unwrap_err()
            .contains("找不到")
    );
    config.local_router_enabled = false;
    assert!(
        config_after_route_enabled_change(&config, "route", false, 3)
            .unwrap_err()
            .contains("只读")
    );
    config.local_router_enabled = true;
    let route = &mut config.profiles[0];
    route.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    route.source_provider_id = Some("openai".into());
    route.enabled = false;
    config = config.normalize();
    config.official_account_available_this_launch = false;
    assert!(
        config_after_route_enabled_change(&config, "route", true, 3)
            .unwrap_err()
            .contains("登录态")
    );
    config.profiles[0].official_account_id = Some("stored-account".into());
    let enabled = config_after_route_enabled_change(&config, "route", true, 3).unwrap();
    assert!(enabled.profiles[0].enabled);
}

#[test]
fn deleting_a_route_falls_back_global_default_and_dependent_subagent_roles() {
    let route_a = configured_route("route-a", Some("model-a"));
    let route_b = configured_route("route-b", Some("model-b"));
    let mut roles = crate::config::uniform_subagent_roles("route-b/model-b", "high");
    roles.insert(
        crate::config::SUBAGENT_ROLE_WORKER.into(),
        crate::config::SubagentRoleConfig::new("route-a/model-a", "medium"),
    );
    let previous = CodeyConfig {
        settings_revision: 7,
        active_profile_id: route_b.id.clone(),
        profiles: vec![route_a, route_b],
        selected_models_by_provider: BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        manual_third_party_models_by_provider: BTreeMap::from([(
            "route-b".into(),
            vec!["model-b".into()],
        )]),
        declared_official_models_by_provider: BTreeMap::from([(
            "route-b".into(),
            vec!["gpt-5.6-terra".into()],
        )]),
        upstream_models_by_provider: BTreeMap::from([(
            "route-b".into(),
            vec!["model-b".into(), "gpt-5.6-terra".into()],
        )]),
        upstream_speed_tiers_by_provider: BTreeMap::from([("route-b".into(), BTreeMap::new())]),
        default_model: "route-b/model-b".into(),
        subagent_model: "route-b/model-b".into(),
        subagent_reasoning_effort: "high".into(),
        subagent_roles: roles,
        ..CodeyConfig::default()
    }
    .normalize();

    let next = config_after_route_deletion(&previous, "route-b").unwrap();

    assert_eq!(next.settings_revision, 8);
    assert_eq!(next.active_profile_id, "route-a");
    assert_eq!(next.default_model, "route-a/model-a");
    assert_eq!(next.subagent_model, "route-a/model-a");
    assert!(
        next.subagent_roles
            .values()
            .all(|selection| selection.model == "route-a/model-a")
    );
    assert!(!next.selected_models_by_provider.contains_key("route-b"));
    assert!(
        !next
            .manual_third_party_models_by_provider
            .contains_key("route-b")
    );
    assert!(
        !next
            .declared_official_models_by_provider
            .contains_key("route-b")
    );
    assert!(!next.upstream_models_by_provider.contains_key("route-b"));
    assert!(
        !next
            .upstream_speed_tiers_by_provider
            .contains_key("route-b")
    );

    let valid_aliases = next
        .runtime_model_targets()
        .into_iter()
        .map(|target| target.alias)
        .collect::<HashSet<_>>();
    assert!(valid_aliases.contains(&next.default_model));
    assert!(
        next.subagent_roles
            .values()
            .all(|selection| valid_aliases.contains(&selection.model))
    );
}

#[test]
fn deleting_a_route_used_only_by_one_role_falls_back_to_the_existing_default() {
    let route_a = configured_route("route-a", Some("model-a"));
    let route_b = configured_route("route-b", Some("model-b"));
    let mut roles = crate::config::uniform_subagent_roles("route-a/model-a", "high");
    roles.insert(
        crate::config::SUBAGENT_ROLE_EXPLORER.into(),
        crate::config::SubagentRoleConfig::new("route-b/model-b", "low"),
    );
    let previous = CodeyConfig {
        active_profile_id: route_a.id.clone(),
        profiles: vec![route_a, route_b],
        selected_models_by_provider: BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        default_model: "route-a/model-a".into(),
        subagent_model: "route-a/model-a".into(),
        subagent_reasoning_effort: "high".into(),
        subagent_roles: roles,
        ..CodeyConfig::default()
    }
    .normalize();

    let next = config_after_route_deletion(&previous, "route-b").unwrap();

    assert_eq!(next.default_model, "route-a/model-a");
    assert_eq!(next.subagent_model, "route-a/model-a");
    assert_eq!(
        next.subagent_roles[crate::config::SUBAGENT_ROLE_EXPLORER].model,
        "route-a/model-a"
    );
    assert_eq!(
        next.subagent_roles[crate::config::SUBAGENT_ROLE_EXPLORER].reasoning_effort,
        "low"
    );
}

#[test]
fn deleting_an_unrelated_route_preserves_valid_global_model_references() {
    let route_a = configured_route("route-a", Some("model-a"));
    let route_b = configured_route("route-b", Some("model-b"));
    let previous = CodeyConfig {
        active_profile_id: route_a.id.clone(),
        profiles: vec![route_a, route_b],
        selected_models_by_provider: BTreeMap::from([
            ("route-a".into(), vec!["model-a".into()]),
            ("route-b".into(), vec!["model-b".into()]),
        ]),
        default_model: "route-a/model-a".into(),
        subagent_model: "route-a/model-a".into(),
        subagent_reasoning_effort: "high".into(),
        subagent_roles: crate::config::uniform_subagent_roles("route-a/model-a", "high"),
        ..CodeyConfig::default()
    }
    .normalize();

    let next = config_after_route_deletion(&previous, "route-b").unwrap();

    assert_eq!(next.default_model, "route-a/model-a");
    assert_eq!(next.subagent_model, "route-a/model-a");
    assert!(
        next.subagent_roles
            .values()
            .all(|selection| selection.model == "route-a/model-a")
    );
}

#[test]
fn deleting_the_only_modeled_route_clears_stale_default_and_uses_product_subagent_default() {
    let route_a = configured_route("route-a", None);
    let route_b = configured_route("route-b", Some("model-b"));
    let previous = CodeyConfig {
        active_profile_id: route_b.id.clone(),
        profiles: vec![route_a, route_b],
        selected_models_by_provider: BTreeMap::from([("route-b".into(), vec!["model-b".into()])]),
        default_model: "route-b/model-b".into(),
        subagent_model: "route-b/model-b".into(),
        subagent_reasoning_effort: "high".into(),
        subagent_roles: crate::config::uniform_subagent_roles("route-b/model-b", "high"),
        ..CodeyConfig::default()
    }
    .normalize();

    let next = config_after_route_deletion(&previous, "route-b").unwrap();

    assert!(next.default_model.is_empty());
    assert_eq!(next.subagent_model, crate::config::DEFAULT_SUBAGENT_MODEL);
    assert!(
        next.subagent_roles
            .values()
            .all(|selection| { selection.model == crate::config::DEFAULT_SUBAGENT_MODEL })
    );
}

#[test]
fn syncing_one_route_does_not_change_another_routes_models() {
    let home = tempfile::tempdir().unwrap();
    let mut config = CodeyConfig::default();
    config
        .upstream_models_by_provider
        .insert("route-a".into(), vec!["route-a-model".into()]);
    config
        .selected_models_by_provider
        .insert("route-a".into(), vec!["route-a-model".into()]);
    config
        .selected_models_by_provider
        .insert("route-b".into(), vec!["route-b-manual".into()]);

    let synced = config_with_provider_model_sync(
        &config,
        "route-b",
        vec!["route-b-upstream".into()],
        home.path(),
    );

    assert_eq!(
        synced.upstream_models_by_provider["route-a"],
        ["route-a-model"]
    );
    assert_eq!(
        synced.selected_models_by_provider["route-a"],
        ["route-a-model"]
    );
    assert_eq!(
        synced.upstream_models_by_provider["route-b"],
        ["route-b-upstream", "route-b-manual"]
    );
}

#[test]
fn requested_model_lists_enforce_count_and_id_limits() {
    let too_many = (0..=provider_models::MAX_PROVIDER_MODELS)
        .map(|index| format!("model-{index}"))
        .collect::<Vec<_>>();
    assert!(
        validate_requested_model_list_bounds("其他模型", &too_many)
            .unwrap_err()
            .contains("数量超过安全上限")
    );

    let too_long = vec!["m".repeat(provider_models::MAX_PROVIDER_MODEL_ID_BYTES + 1)];
    assert!(
        validate_requested_model_list_bounds("其他模型", &too_long)
            .unwrap_err()
            .contains("ID 超过安全上限")
    );
}

#[test]
fn manual_model_selection_keeps_first_case_insensitive_duplicate() {
    let official = model_catalog::default_official_model_slugs();
    let (_, selected) = validate_manual_model_selection(
        &official,
        &[],
        &[
            "provider-a".into(),
            "provider-a".into(),
            "Provider-A".into(),
            "provider-b".into(),
        ],
    )
    .unwrap();

    assert_eq!(selected, ["provider-a", "provider-b"]);
}

#[test]
fn model_changes_accept_only_the_known_builtin_catalog_fallback() {
    let home = tempfile::tempdir().unwrap();
    let models = vec!["provider-model".to_string()];
    let missing_cache =
        model_catalog::refresh_for_provider(home.path(), false, Some(&models), &models)
            .unwrap_err();

    assert!(model_catalog_fallback(Err(missing_cache), home.path(), &[], &[], &[], "").unwrap());
    assert!(!model_catalog_fallback(Ok(()), home.path(), &[], &[], &[], "").unwrap());
    assert_eq!(
        model_catalog_fallback(
            Err(anyhow::anyhow!("模型目录写入失败")),
            home.path(),
            &[],
            &[],
            &[],
            "",
        )
        .unwrap_err(),
        "模型目录写入失败"
    );
}

#[test]
fn synced_models_are_not_marked_as_manual_sources() {
    let official = model_catalog::default_official_model_slugs();

    let manual = validate_manual_third_party_model_sources(
        &official,
        &["provider-synced".into(), "provider-manual".into()],
        &["provider-synced".into()],
        &[],
        &["provider-synced".into(), "provider-manual".into()],
    )
    .unwrap();

    assert_eq!(manual, ["provider-manual"]);
}

#[test]
fn deleted_model_must_be_a_saved_manual_source() {
    let deleted = ["provider-synced".to_string()]
        .into_iter()
        .collect::<HashSet<_>>();

    let error =
        validate_deleted_models_are_manual(&["provider-manual".into()], &deleted).unwrap_err();

    assert!(error.contains("不是手动添加的其他模型"));
}

#[test]
fn provider_sync_reclassifies_old_selected_models_by_the_raw_upstream_list() {
    let home = tempfile::tempdir().unwrap();
    let mut config = CodeyConfig::default();
    let provider_id = config.current_provider_id().unwrap().to_string();
    config.selected_models_by_provider.insert(
        provider_id.clone(),
        vec!["provider-synced".into(), "provider-manual".into()],
    );

    let synced = config_with_current_provider_model_sync(
        &config,
        vec!["provider-synced".into()],
        true,
        home.path(),
    );

    assert_eq!(
        synced.manual_third_party_models_by_provider[&provider_id],
        ["provider-manual"]
    );
    assert_eq!(
        synced.upstream_models_by_provider[&provider_id],
        ["provider-synced", "provider-manual"]
    );
}

#[test]
fn successful_provider_sync_replaces_auto_review_capability() {
    let home = tempfile::tempdir().unwrap();
    let mut config = CodeyConfig::default();
    let provider_id = config.current_provider_id().unwrap().to_string();

    let supported = config_with_current_provider_model_sync(
        &config,
        vec![
            "provider-model".into(),
            local_router::CODEX_AUTO_REVIEW_MODEL.into(),
        ],
        true,
        home.path(),
    );
    assert!(supported.profiles[0].supports_auto_review);
    assert_eq!(
        supported.upstream_models_by_provider[&provider_id],
        ["provider-model"]
    );

    config = supported;
    let unsupported = config_with_current_provider_model_sync(
        &config,
        vec!["provider-model".into()],
        true,
        home.path(),
    );
    assert!(!unsupported.profiles[0].supports_auto_review);
}

#[test]
fn failed_provider_sync_preserves_auto_review_capability() {
    let home = tempfile::tempdir().unwrap();
    let mut config = CodeyConfig::default();
    let provider_id = config.current_provider_id().unwrap().to_string();
    config.profiles[0].supports_auto_review = true;
    config
        .upstream_models_by_provider
        .insert(provider_id, vec!["saved-model".into()]);

    let fallback = config_with_current_provider_model_sync(
        &config,
        vec!["saved-model".into()],
        false,
        home.path(),
    );

    assert!(fallback.profiles[0].supports_auto_review);
}

#[test]
fn auto_review_cannot_be_saved_as_a_regular_model() {
    let error = validate_regular_route_model_list(
        "其他模型",
        &[local_router::CODEX_AUTO_REVIEW_MODEL.into()],
    )
    .unwrap_err();

    assert!(error.contains("Auto Review 线路能力开关"));
}

#[test]
fn provider_sync_preserves_only_user_declared_official_models() {
    let home = tempfile::tempdir().unwrap();
    let mut config = CodeyConfig::default();
    let provider_id = config.current_provider_id().unwrap().to_string();
    config.upstream_models_by_provider.insert(
        provider_id.clone(),
        vec!["gpt-5.6-sol".into(), "gpt-5.6-luna".into()],
    );
    config
        .declared_official_models_by_provider
        .insert(provider_id.clone(), vec![" GPT-5.6-SOL ".into()]);

    let synced = config_with_current_provider_model_sync(
        &config,
        vec!["provider-custom-model".into()],
        true,
        home.path(),
    );

    assert_eq!(
        synced.upstream_models_by_provider[&provider_id],
        ["provider-custom-model", "gpt-5.6-sol"]
    );
}

#[test]
fn provider_model_refresh_preserves_subagent_settings_when_no_replacement_is_selected() {
    let home = tempfile::tempdir().unwrap();
    let mut config = CodeyConfig {
        subagent_optimization: true,
        subagent_model: "gpt-5.6-sol".into(),
        subagent_reasoning_effort: "high".into(),
        subagent_roles: crate::config::uniform_subagent_roles("gpt-5.6-sol", "high"),
        ..CodeyConfig::default()
    };
    let provider_id = config.current_provider_id().unwrap().to_string();
    config
        .upstream_models_by_provider
        .insert(provider_id, vec!["gpt-5.6-sol".into()]);

    let synced = config_with_current_provider_model_sync(
        &config,
        vec!["provider-custom-model".into()],
        true,
        home.path(),
    );

    assert!(synced.subagent_optimization);
    assert_eq!(synced.subagent_model, "gpt-5.6-sol");
    assert_eq!(synced.subagent_reasoning_effort, "high");
}

#[tokio::test]
async fn startup_model_sync_does_not_publish_memory_when_persistence_fails() {
    let directory = tempfile::tempdir().unwrap();
    let latest = CodeyConfig::default();
    let mut next = latest.clone();
    let provider_id = next.current_provider_id().unwrap().to_string();
    next.upstream_models_by_provider
        .insert(provider_id.clone(), vec!["provider-new".into()]);
    next.upstream_speed_tiers_by_provider
        .insert(provider_id, BTreeMap::new());
    let state = Arc::new(AppState {
        store: crate::config::ConfigStore::new(directory.path()),
        config: tokio::sync::RwLock::new(latest.clone()),
        ..AppState::default()
    });

    let committed = commit_startup_model_sync(&state, latest.clone(), next, true).await;

    assert_eq!(committed, latest);
    assert_eq!(*state.config.read().await, latest);
}

#[tokio::test]
async fn startup_speed_declarations_are_committed_and_reloaded_with_model_ids() {
    let directory = tempfile::tempdir().unwrap();
    let latest = CodeyConfig::default();
    let mut next = latest.clone();
    let provider_id = next.current_provider_id().unwrap().to_string();
    next.upstream_models_by_provider
        .insert(provider_id.clone(), vec!["future-model".into()]);
    next.upstream_speed_tiers_by_provider.insert(
        provider_id,
        BTreeMap::from([(
            "future-model".into(),
            model_catalog::ModelSpeedTiers::from_model(
                &json!({"additional_speed_tiers":["future"]}),
            )
            .unwrap(),
        )]),
    );
    let state = Arc::new(AppState {
        store: crate::config::ConfigStore::new(directory.path().join("config.json")),
        config: tokio::sync::RwLock::new(latest.clone()),
        ..AppState::default()
    });
    let committed = commit_startup_model_sync(&state, latest, next, true).await;
    let restored = state.store.load().unwrap();
    assert!(!restored.upstream_speed_tiers_by_provider.is_empty());
    assert_eq!(
        restored.upstream_speed_tiers_by_provider,
        committed.upstream_speed_tiers_by_provider
    );
    assert_eq!(
        restored.upstream_models_by_provider,
        committed.upstream_models_by_provider
    );
    assert_eq!(*state.config.read().await, committed);
}

#[tokio::test]
async fn disabled_local_router_discards_a_stale_startup_model_sync_commit() {
    let directory = tempfile::tempdir().unwrap();
    let latest = CodeyConfig {
        local_router_enabled: false,
        ..CodeyConfig::default()
    };
    let mut next = latest.clone();
    let provider_id = next.current_provider_id().unwrap().to_string();
    next.upstream_models_by_provider
        .insert(provider_id, vec!["must-not-persist".into()]);
    let state = Arc::new(AppState {
        store: crate::config::ConfigStore::new(directory.path().join("config.json")),
        config: tokio::sync::RwLock::new(latest.clone()),
        ..AppState::default()
    });

    let committed = commit_startup_model_sync(&state, latest.clone(), next, true).await;

    assert_eq!(committed, latest);
    assert_eq!(*state.config.read().await, latest);
    assert!(!state.store.path().exists());
}

#[test]
fn startup_fallback_persists_only_reconciled_subagent_defaults() {
    let mut persisted = CodeyConfig {
        subagent_optimization: true,
        subagent_model: "gpt-5.6-luna".into(),
        subagent_reasoning_effort: "high".into(),
        subagent_roles: crate::config::uniform_subagent_roles("gpt-5.6-luna", "high"),
        ..CodeyConfig::default()
    };
    let provider_id = persisted.current_provider_id().unwrap().to_string();
    persisted
        .upstream_models_by_provider
        .insert(provider_id.clone(), vec!["saved-model".into()]);

    let mut runtime_fallback = persisted.clone();
    runtime_fallback
        .upstream_models_by_provider
        .insert(provider_id.clone(), vec!["fallback-model".into()]);
    runtime_fallback.subagent_model = crate::config::DEFAULT_SUBAGENT_MODEL.into();
    runtime_fallback.subagent_roles.insert(
        crate::config::SUBAGENT_ROLE_DEFAULT.into(),
        crate::config::SubagentRoleConfig::new(crate::config::DEFAULT_SUBAGENT_MODEL, "high"),
    );

    let next = config_with_reconciled_subagent_defaults(&persisted, &runtime_fallback);

    assert_eq!(
        next.upstream_models_by_provider.get(&provider_id),
        Some(&vec!["saved-model".into()])
    );
    assert_eq!(next.subagent_model, crate::config::DEFAULT_SUBAGENT_MODEL);
    assert_eq!(next.subagent_reasoning_effort, "high");
}

#[test]
fn renderer_catalog_routes_every_model_through_the_codey_router_carrier() {
    let mut official = ProviderProfile::new("官方线路");
    official.id = "official-profile".into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.short_name.clear();
    official.normalize();

    let mut relay = ProviderProfile::new("中转线路");
    relay.id = "relay".into();
    relay.base_url = "https://relay.example/v1".into();
    relay.api_key = "relay-key".into();
    relay.normalize();

    let mut config = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official, relay],
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    };
    config
        .selected_models_by_provider
        .insert("relay".into(), vec!["gpt-5.6-sol".into()]);
    config.default_model = "relay/gpt-5.6-sol".into();
    config = config.normalize();

    let model_state = model_catalog::ModelSelectionState {
        official_models: vec![model_catalog::OfficialModelAvailability {
            slug: "gpt-5.6-sol".into(),
            display_name: "GPT-5.6 Sol".into(),
            supported: true,
            supported_reasoning_efforts: vec!["medium".into()],
            default_reasoning_effort: "medium".into(),
        }],
        official_model_ids: vec!["gpt-5.6-sol".into()],
        third_party_models: Vec::new(),
        third_party_model_metadata: Vec::new(),
        manual_third_party_models: Vec::new(),
        upstream_models: Vec::new(),
        synced_ultrafast_models: Vec::new(),
        default_model: "gpt-5.6-sol".into(),
    };

    let catalog = renderer_model_catalog_value(&config, &model_state);
    let model_names = catalog["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model.as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(model_names.contains(&"gpt-5.6-sol"));
    assert!(model_names.contains(&"relay/gpt-5.6-sol"));
    assert_eq!(catalog["default_model"].as_str(), Some("relay/gpt-5.6-sol"));
    assert_eq!(
        catalog["model_provider"].as_str(),
        Some(local_router::ROUTER_PROVIDER_ID)
    );
    assert_eq!(catalog["provider_name"].as_str(), Some("中转线路"));

    let official_metadata = catalog["model_metadata"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["model"].as_str() == Some("gpt-5.6-sol"))
        .unwrap();
    assert_eq!(
        official_metadata["display_name"].as_str(),
        Some("[官方] gpt-5.6-sol")
    );
    assert_eq!(official_metadata["route_name"].as_str(), Some("官方线路"));
    assert_eq!(official_metadata["route_prefix"].as_str(), Some("官方"));
    assert_eq!(
        official_metadata["provider_id"].as_str(),
        Some(local_router::ROUTER_PROVIDER_ID)
    );
    assert_eq!(
        official_metadata["source_model"].as_str(),
        Some("gpt-5.6-sol")
    );
    assert_eq!(
        official_metadata["route_provider_id"].as_str(),
        Some("openai")
    );
    assert_eq!(official_metadata["official_account"], true);
    assert_eq!(
        official_metadata["upstream_model"].as_str(),
        Some("gpt-5.6-sol")
    );
    let relay_metadata = catalog["model_metadata"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["model"].as_str() == Some("relay/gpt-5.6-sol"))
        .unwrap();
    assert_eq!(relay_metadata["official_account"], false);
    assert_eq!(official_metadata["supports_remote_compaction"], true);
    assert_eq!(relay_metadata["supports_remote_compaction"], false);
    assert_eq!(
        relay_metadata["provider_id"],
        local_router::ROUTER_PROVIDER_ID
    );

    for profile in &mut config.profiles {
        profile.name.clear();
    }
    let short_name_only_catalog = renderer_model_catalog_value(&config.normalize(), &model_state);
    assert_eq!(short_name_only_catalog["models"], catalog["models"]);
    for metadata in short_name_only_catalog["model_metadata"]
        .as_array()
        .unwrap()
    {
        assert_eq!(metadata["route_name"], "");
        assert!(!metadata["route_prefix"].as_str().unwrap().is_empty());
    }
}

#[test]
fn renderer_catalog_qualifies_official_models_for_every_stored_account() {
    let mut first = ProviderProfile::new("主力账号");
    first.source_provider_id = Some("openai".into());
    first.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    first.official_account_id = Some("acct-one".into());
    first.normalize();
    let mut second = ProviderProfile::new("备用账号");
    second.source_provider_id = Some("openai".into());
    second.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    second.official_account_id = Some("acct-two".into());
    second.normalize();

    let mut config = CodeyConfig {
        // 默认登录缺失时，存储账号的线路仍然由本地路由直接转发。
        official_account_available_this_launch: false,
        ..CodeyConfig::default()
    };
    config.apply_launch_official_profiles(vec![first, second]);
    let config = config.normalize();
    let provider_id = config.profiles[0].provider_id().to_string();

    let model_state = model_catalog::ModelSelectionState {
        official_models: vec![model_catalog::OfficialModelAvailability {
            slug: "gpt-5.6-sol".into(),
            display_name: "GPT-5.6 Sol".into(),
            supported: true,
            supported_reasoning_efforts: vec!["medium".into()],
            default_reasoning_effort: "medium".into(),
        }],
        official_model_ids: vec!["gpt-5.6-sol".into()],
        third_party_models: Vec::new(),
        third_party_model_metadata: Vec::new(),
        manual_third_party_models: Vec::new(),
        upstream_models: Vec::new(),
        synced_ultrafast_models: Vec::new(),
        default_model: "gpt-5.6-sol".into(),
    };

    let catalog = renderer_model_catalog_value(&config, &model_state);
    let model_names = catalog["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model.as_str().unwrap())
        .collect::<Vec<_>>();
    // 多条官方线路并存时，原生模型名会合并成一条，必须带线路前缀区分账号。
    let expected_alias = local_router::model_alias(&provider_id, "gpt-5.6-sol");
    assert!(
        model_names.contains(&expected_alias.as_str()),
        "{model_names:?}"
    );
    assert!(!model_names.contains(&"gpt-5.6-sol"), "{model_names:?}");
    let metadata = catalog["model_metadata"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["model"].as_str() == Some(expected_alias.as_str()))
        .unwrap();
    assert_eq!(metadata["official_account"], true);
    assert_eq!(
        metadata["route_provider_id"].as_str(),
        Some(provider_id.as_str())
    );
}

#[test]
fn renderer_catalog_keeps_multi_segment_models_from_a_non_current_route() {
    let active = configured_route("active-route", Some("active-model"));
    let mut tokenrouter = configured_route("tokenrouter", Some("z-ai/glm-5.3-free"));
    tokenrouter.name = "TokenRouter".into();
    tokenrouter.short_name = "tokenrouter".into();

    let config = CodeyConfig {
        active_profile_id: active.id.clone(),
        profiles: vec![active, tokenrouter],
        selected_models_by_provider: BTreeMap::from([
            ("active-route".into(), vec!["active-model".into()]),
            ("tokenrouter".into(), vec!["z-ai/glm-5.3-free".into()]),
        ]),
        upstream_models_by_provider: BTreeMap::from([
            ("active-route".into(), vec!["active-model".into()]),
            ("tokenrouter".into(), vec!["z-ai/glm-5.3-free".into()]),
        ]),
        ..CodeyConfig::default()
    }
    .normalize();
    let active_model_state = model_catalog::ModelSelectionState {
        third_party_models: vec!["active-model".into()],
        upstream_models: vec!["active-model".into()],
        default_model: "active-model".into(),
        ..Default::default()
    };

    let catalog = renderer_model_catalog_value(&config, &active_model_state);
    assert!(
        catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model.as_str() == Some("tokenrouter/z-ai/glm-5.3-free"))
    );
    let tokenrouter_metadata = catalog["model_metadata"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["model"].as_str() == Some("tokenrouter/z-ai/glm-5.3-free"))
        .unwrap();
    assert_eq!(
        tokenrouter_metadata["source_model"].as_str(),
        Some("z-ai/glm-5.3-free")
    );
    assert_eq!(
        tokenrouter_metadata["route_provider_id"].as_str(),
        Some("tokenrouter")
    );
}

#[test]
fn provider_route_restart_detection_ignores_model_only_changes() {
    let mut route_a = crate::config::ProviderProfile::new("Route A");
    route_a.id = "route-a".into();
    route_a.base_url = "https://route-a.example/v1".into();
    route_a.api_key = "route-a-secret".into();
    let mut route_b = crate::config::ProviderProfile::new("Route B");
    route_b.id = "route-b".into();
    route_b.base_url = "https://route-b.example/v1".into();
    route_b.api_key = "route-b-secret".into();
    let applied = CodeyConfig {
        active_profile_id: "route-a".into(),
        profiles: vec![route_a, route_b],
        ..CodeyConfig::default()
    };
    let mut current = applied.clone();
    current.active_profile_id = "route-b".into();
    current.profiles[0].name = "Renamed Route A".into();
    current.default_model = "route-b/provider-default".into();
    current
        .selected_models_by_provider
        .insert("route-a".into(), vec!["route-a-model".into()]);

    assert!(!provider_route_requires_restart(&applied, &current));
    assert!(!websocket_transport_requires_restart(&applied, &current));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &current
    ));
}

#[test]
fn provider_route_restart_detection_catches_route_connection_changes() {
    let mut applied = CodeyConfig::default();
    applied.profiles[0].base_url = "https://route-a.example/v1".into();
    applied.profiles[0].api_key = "route-a-secret".into();
    let mut changed = applied.clone();
    changed.profiles[0].base_url = "https://route-a.example/v2".into();

    assert!(provider_route_requires_restart(&applied, &changed));
}

#[test]
fn official_gateway_changes_hot_reload_without_restarting_runtime() {
    let mut official = crate::config::ProviderProfile::new("Official");
    official.id = "official-route".into();
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.official_account = true;
    official.official_account_id = Some("account-1".into());
    official.base_url = "https://gateway-a.example/v1".into();
    official.normalize();
    let applied = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    };

    let mut changed = applied.clone();
    changed.profiles[0].base_url = "https://gateway-b.example/v1".into();
    changed.profiles[0].normalize();

    assert!(!provider_route_requires_restart(&applied, &changed));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &changed
    ));
    let delivered = config_with_launch_pinned_transport(&applied, &changed);
    assert_eq!(
        delivered.profiles[0].normalized_base_url(),
        "https://gateway-b.example/v1"
    );

    changed.profiles[0].base_url.clear();
    changed.profiles[0].normalize();
    assert!(!provider_route_requires_restart(&applied, &changed));
    let delivered = config_with_launch_pinned_transport(&applied, &changed);
    assert!(delivered.profiles[0].normalized_base_url().is_empty());
}

#[test]
fn built_in_router_hot_reloads_added_and_removed_third_party_routes() {
    let mut route_a = crate::config::ProviderProfile::new("Route A");
    route_a.id = "route-a".into();
    route_a.base_url = "https://route-a.example/v1".into();
    route_a.api_key = "route-a-secret".into();
    let mut route_b = crate::config::ProviderProfile::new("Route B");
    route_b.id = "route-b".into();
    route_b.base_url = "https://route-b.example/v1".into();
    route_b.api_key = "route-b-secret".into();
    let applied = CodeyConfig {
        active_profile_id: "route-a".into(),
        profiles: vec![route_a.clone(), route_b],
        ..CodeyConfig::default()
    };

    let after_delete = CodeyConfig {
        active_profile_id: "route-a".into(),
        profiles: vec![route_a],
        ..applied.clone()
    };
    assert!(provider_route_requires_restart(&applied, &after_delete));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied,
        &after_delete
    ));
    assert!(!remote_compaction_transport_requires_restart(
        &applied,
        &after_delete
    ));

    let mut route_c = crate::config::ProviderProfile::new("Route C");
    route_c.id = "route-c".into();
    route_c.base_url = "https://route-c.example/v1".into();
    route_c.api_key = "route-c-secret".into();
    let mut after_add = applied.clone();
    after_add.profiles.push(route_c);
    assert!(provider_route_requires_restart(&applied, &after_add));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &after_add
    ));
    assert!(!remote_compaction_transport_requires_restart(
        &applied, &after_add
    ));
}

#[test]
fn websocket_model_changes_hot_reload_with_capabilities_pending_restart() {
    let mut route = crate::config::ProviderProfile::new("WS Route");
    route.id = "route-ws".into();
    route.base_url = "https://route-ws.example/v1".into();
    route.api_key = "route-ws-secret".into();
    route.supports_websockets = true;
    route.normalize();
    let mut applied = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    applied
        .selected_models_by_provider
        .insert("route-ws".into(), vec!["model-a".into()]);

    let mut after_add = applied.clone();
    after_add
        .selected_models_by_provider
        .get_mut("route-ws")
        .unwrap()
        .push("model-b".into());
    assert!(!websocket_transport_requires_restart(&applied, &after_add));
    assert!(!provider_route_requires_restart(&applied, &after_add));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &after_add
    ));

    let mut after_delete = applied.clone();
    after_delete
        .selected_models_by_provider
        .insert("route-ws".into(), vec!["model-b".into()]);
    assert!(!websocket_transport_requires_restart(
        &applied,
        &after_delete
    ));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied,
        &after_delete
    ));
}

#[test]
fn reordering_models_on_websocket_and_web_search_routes_needs_no_restart() {
    let mut route = crate::config::ProviderProfile::new("WS Route");
    route.id = "route-ws".into();
    route.base_url = "https://route-ws.example/v1".into();
    route.api_key = "route-ws-secret".into();
    route.supports_websockets = true;
    route.supports_native_web_search = true;
    route.normalize();
    let mut applied = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    applied
        .selected_models_by_provider
        .insert("route-ws".into(), vec!["model-a".into(), "model-b".into()]);
    applied = applied.normalize();
    assert_eq!(
        applied.runtime_websocket_model_aliases(),
        ["route-ws/model-a", "route-ws/model-b"]
    );

    let reordered = config_with_reordered_route_models(
        &applied,
        "route-ws",
        &["model-b".into(), "model-a".into()],
        applied.settings_revision,
    )
    .unwrap();
    assert_eq!(
        reordered.runtime_websocket_model_aliases(),
        ["route-ws/model-b", "route-ws/model-a"]
    );
    assert!(!websocket_transport_requires_restart(&applied, &reordered));
    assert!(!native_web_search_capability_requires_restart(
        &applied, &reordered
    ));
    assert!(!provider_route_requires_restart(&applied, &reordered));
    assert!(!crate::commands::provider_route_restart_required_for_runtime(&applied, &reordered));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &reordered
    ));
}

#[test]
fn websocket_switch_changes_hot_reload_in_router_mode_and_require_restart_in_native_mode() {
    let mut route = crate::config::ProviderProfile::new("Responses Route");
    route.id = "route-a".into();
    route.base_url = "https://route-a.example/v1".into();
    route.api_key = "route-a-secret".into();
    route.normalize();
    let mut applied = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    applied
        .selected_models_by_provider
        .insert("route-a".into(), vec!["model-a".into()]);

    let mut enabled = applied.clone();
    enabled.profiles[0].supports_websockets = true;
    assert!(!websocket_transport_requires_restart(&applied, &enabled));
    assert!(provider_route_requires_restart(&applied, &enabled));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &enabled
    ));
    assert!(!crate::commands::provider_route_restart_required_for_runtime(&applied, &enabled));

    assert!(!websocket_transport_requires_restart(&enabled, &applied));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &enabled, &applied
    ));

    let mut mixed = enabled.clone();
    let mut http_route = crate::config::ProviderProfile::new("HTTP Route");
    http_route.id = "route-http".into();
    http_route.base_url = "https://route-http.example/v1".into();
    http_route.api_key = "route-http-secret".into();
    http_route.normalize();
    mixed.profiles.push(http_route);
    assert!(!websocket_transport_requires_restart(&enabled, &mixed));
    assert!(provider_route_requires_restart(&enabled, &mixed));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &enabled, &mixed
    ));
}

#[test]
fn websocket_switch_and_protocol_switch_hot_reload_and_pin_helper_still_isolates_transport() {
    let mut route = crate::config::ProviderProfile::new("自建");
    route.id = "route-self".into();
    route.base_url = "https://route-self.example/v1".into();
    route.api_key = "route-self-secret".into();
    let mut applied = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    applied
        .selected_models_by_provider
        .insert("route-self".into(), vec!["gpt-5.6-luna".into()]);

    let mut current = applied.clone();
    current.profiles[0].supports_websockets = true;
    current.selected_models_by_provider.insert(
        "route-self".into(),
        vec!["gpt-5.6-luna".into(), "gpt-6-astra".into()],
    );
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &current
    ));

    let delivered = config_with_launch_pinned_transport(&applied, &current);
    assert!(!delivered.profiles[0].supports_websockets);

    // 协议切换在本地路由下直接热更新；若走启动回退固定函数，仍连同 base_url / api_key / 请求头一起固定。
    let mut websocket_applied = applied.clone();
    websocket_applied.profiles[0].supports_websockets = true;
    websocket_applied.profiles[0]
        .model_request_headers
        .insert("x-old".into(), "1".into());
    let mut switched_protocol = websocket_applied.clone();
    switched_protocol.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    switched_protocol.profiles[0].base_url = "https://chat-new.example/v1".into();
    switched_protocol.profiles[0].api_key = "chat-new-key".into();
    switched_protocol.profiles[0].model_request_headers.clear();
    assert!(runtime_supports_current_routes_for_hot_reload(
        &websocket_applied,
        &switched_protocol
    ));
    let pinned_protocol =
        config_with_launch_pinned_transport(&websocket_applied, &switched_protocol);
    assert_eq!(
        pinned_protocol.profiles[0].upstream_protocol,
        crate::config::UPSTREAM_PROTOCOL_OPENAI_RESPONSES
    );
    assert_eq!(
        pinned_protocol.profiles[0].base_url,
        websocket_applied.profiles[0].base_url
    );
    assert_eq!(
        pinned_protocol.profiles[0].api_key,
        websocket_applied.profiles[0].api_key
    );
    assert_eq!(
        pinned_protocol.profiles[0].model_request_headers,
        websocket_applied.profiles[0].model_request_headers
    );
    assert!(pinned_protocol.profiles[0].supports_websockets);

    // 不影响启动期能力（WebSocket / 原生搜索均关闭）的协议切换随新凭据一起热更新生效。
    let mut http_applied = applied.clone();
    http_applied.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_OPENAI_CHAT_COMPLETIONS.into();
    let mut http_switched = http_applied.clone();
    http_switched.profiles[0].upstream_protocol =
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES.into();
    http_switched.profiles[0].base_url = "https://anthropic.example/v1".into();
    http_switched.profiles[0].api_key = "anthropic-key".into();
    assert!(runtime_supports_current_routes_for_hot_reload(
        &http_applied,
        &http_switched
    ));
    let hot_reloaded = config_with_launch_pinned_transport(&http_applied, &http_switched);
    assert_eq!(
        hot_reloaded.profiles[0].upstream_protocol,
        crate::config::UPSTREAM_PROTOCOL_ANTHROPIC_MESSAGES
    );
    assert_eq!(
        hot_reloaded.profiles[0].base_url,
        "https://anthropic.example/v1"
    );
    assert_eq!(hot_reloaded.profiles[0].api_key, "anthropic-key");
    let model_state = model_catalog::ModelSelectionState {
        third_party_models: vec!["gpt-5.6-luna".into(), "gpt-6-astra".into()],
        default_model: "gpt-5.6-luna".into(),
        ..Default::default()
    };
    let catalog = renderer_model_catalog_value(&delivered, &model_state);
    assert!(
        catalog["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|model| model.as_str() == Some("route-self/gpt-6-astra"))
    );
}

#[test]
fn native_web_search_models_and_capability_switch_hot_reload_in_router_mode() {
    let mut route = crate::config::ProviderProfile::new("Search Route");
    route.id = "route-search".into();
    route.base_url = "https://route-search.example/v1".into();
    route.api_key = "route-search-secret".into();
    route.normalize();
    let mut applied = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    applied
        .selected_models_by_provider
        .insert("route-search".into(), vec!["model-a".into()]);

    let mut enabled = applied.clone();
    enabled.profiles[0].supports_native_web_search = true;
    assert!(!native_web_search_capability_requires_restart(
        &applied, &enabled
    ));
    assert!(provider_route_requires_restart(&applied, &enabled));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &enabled
    ));
    assert!(!crate::commands::provider_route_restart_required_for_runtime(&applied, &enabled));

    let mut after_add = enabled.clone();
    after_add
        .selected_models_by_provider
        .get_mut("route-search")
        .unwrap()
        .push("model-b".into());
    assert!(!native_web_search_capability_requires_restart(
        &enabled, &after_add
    ));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &enabled, &after_add
    ));
    let mut after_delete = after_add.clone();
    after_delete
        .selected_models_by_provider
        .insert("route-search".into(), vec!["model-b".into()]);
    assert!(runtime_supports_current_routes_for_hot_reload(
        &enabled,
        &after_delete
    ));
}

#[test]
fn remote_compaction_protocol_selection_hot_reloads_without_changing_provider_identity() {
    use crate::config::RemoteCompactionProtocol;
    let mut route = ProviderProfile::new("Relay");
    route.base_url = "https://relay.example/v1".into();
    route.api_key = "key".into();
    route.supports_remote_compaction = true;
    let applied = CodeyConfig {
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    let mut current = applied.clone();
    current.profiles[0].remote_compaction_protocol = RemoteCompactionProtocol::CompactEndpoint;
    assert!(!remote_compaction_transport_requires_restart(
        &applied, &current
    ));
    assert!(!provider_route_requires_restart(&applied, &current));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &current
    ));
    let pinned = config_with_launch_pinned_transport(&applied, &current);
    assert_eq!(
        pinned.profiles[0].remote_compaction_protocol,
        RemoteCompactionProtocol::CompactEndpoint
    );
}

#[test]
fn remote_compaction_capability_changes_hot_reload_with_one_provider() {
    let mut route = crate::config::ProviderProfile::new("Responses Route");
    route.id = "route-a".into();
    route.base_url = "https://route-a.example/v1".into();
    route.api_key = "route-a-secret".into();
    route.normalize();
    let applied = CodeyConfig {
        active_profile_id: route.id.clone(),
        profiles: vec![route],
        ..CodeyConfig::default()
    };
    let mut enabled = applied.clone();
    enabled.profiles[0].supports_remote_compaction = true;

    assert!(!remote_compaction_transport_requires_restart(
        &applied, &enabled
    ));
    assert!(!provider_route_requires_restart(&applied, &enabled));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &applied, &enabled
    ));
    assert!(!remote_compaction_transport_requires_restart(
        &enabled, &applied
    ));
    assert!(
        config_with_launch_pinned_transport(&applied, &enabled).profiles[0]
            .supports_remote_compaction
    );
    assert!(
        !config_with_launch_pinned_transport(&enabled, &applied).profiles[0]
            .supports_remote_compaction
    );

    let mut mixed = enabled.clone();
    let mut other = mixed.profiles[0].clone();
    other.id = "route-b".into();
    other.supports_remote_compaction = false;
    mixed.profiles.push(other);
    let mut swapped = mixed.clone();
    swapped.profiles[0].supports_remote_compaction = false;
    swapped.profiles[1].supports_remote_compaction = true;
    assert_eq!(
        mixed.remote_compaction_mode(),
        swapped.remote_compaction_mode()
    );
    assert!(!remote_compaction_transport_requires_restart(
        &mixed, &swapped
    ));
}

#[test]
fn official_websocket_transport_is_automatic_and_login_scoped() {
    let mut official = crate::config::ProviderProfile::new("OpenAI 官方直登");
    official.id = crate::config::DERIVED_OFFICIAL_PROFILE_ID.into();
    official.source_provider_id = Some("openai".into());
    official.auth_mode = crate::config::AUTH_MODE_OFFICIAL_ACCOUNT.into();
    official.normalize();

    let mut available = CodeyConfig {
        active_profile_id: official.id.clone(),
        profiles: vec![official],
        official_account_available_this_launch: true,
        ..CodeyConfig::default()
    }
    .normalize();
    available
        .selected_models_by_provider
        .insert("openai".into(), vec!["gpt-5.6-sol".into()]);

    assert!(available.runtime_supports_websockets());
    assert_eq!(
        available.runtime_websocket_model_aliases(),
        vec!["gpt-5.6-sol"]
    );

    let mut unavailable = available.clone();
    unavailable.official_account_available_this_launch = false;
    assert!(!unavailable.runtime_supports_websockets());
    assert!(unavailable.runtime_websocket_model_aliases().is_empty());
    // 本地路由下官方账号登录态与 WS 能力随热更新直接切换，不再强制重启。
    assert!(!websocket_transport_requires_restart(
        &available,
        &unavailable
    ));
    assert!(runtime_supports_current_routes_for_hot_reload(
        &available,
        &unavailable
    ));
    assert!(
        !crate::commands::provider_route_restart_required_for_runtime(&available, &unavailable)
    );
}

#[test]
#[ignore = "测量模型同步保留手动模型的耗时"]
fn model_merge_scale_bench() {
    for (count, selected) in [(50, 1), (50, 50), (1_000, 1_000), (10_000, 10_000)] {
        let upstream: Vec<_> = (0..count).map(|i| format!("vendor/model-{i:05}")).collect();
        let manual: Vec<_> = (0..selected)
            .map(|i| format!("Vendor/other-{i:05}"))
            .collect();
        let mut samples = vec![];
        for _ in 0..11 {
            let input = upstream.clone();
            let begin = std::time::Instant::now();
            let merged = preserve_selected_third_party_models(input, &manual);
            samples.push(begin.elapsed());
            assert!(merged.iter().eq(upstream.iter().chain(&manual)));
        }
        samples[1..].sort();
        println!(
            "merge upstream={count} selected={selected} first={:?} p50={:?} p95={:?}",
            samples[0], samples[5], samples[10]
        );
    }
}
