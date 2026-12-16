use super::*;
use crate::launcher::CodeyRuntime;
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;

struct DeliveryAttempt {
    catalog: Value,
    reply: oneshot::Sender<Value>,
}

#[tokio::test]
async fn background_apply_coalesces_queued_saves_and_ignores_old_results() {
    use crate::commands::config_apply;
    let mut renderer = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let state = state_with_runtime(&initial, &renderer).await;
    let lifecycle = state.runtime_operation.lock().await;
    for name in ["middle", "latest"] {
        let _commit = state.config_write_lock.lock().await;
        *state.config.write().await = config_with_models(&[name]);
        config_apply::enqueue(&state, false);
    }
    drop(lifecycle);
    let first = renderer.next().await;
    assert_models(&first.catalog, &["latest"]);
    let newest = {
        let _commit = state.config_write_lock.lock().await;
        *state.config.write().await = config_with_models(&["newest"]);
        config_apply::enqueue(&state, false)
    };
    first.reply.send(json!({"ok": true})).unwrap();
    let second = renderer.next().await;
    assert_models(&second.catalog, &["newest"]);
    assert_eq!(config_apply::status(&state), newest);
    second
        .reply
        .send(json!({"ok": false, "error": "test renderer rejected update"}))
        .unwrap();
    let rollback = renderer.next().await;
    assert_models(&rollback.catalog, &["latest"]);
    rollback.reply.send(json!({"ok": true})).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = config_apply::status(&state);
            if result["state"] != "pending" {
                assert_eq!(result["revision"], newest["revision"]);
                assert_eq!(result["state"], "failed");
                assert!(
                    result["error"]
                        .as_str()
                        .unwrap()
                        .contains("test renderer rejected")
                );
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let latest = state.config.read().await.clone();
    assert!(!runtime_config_requires_restart(&state, &latest).await);
    assert_eq!(
        crate::commands::runtime_status(&state).await.unwrap()["restartRequired"],
        false
    );
}

#[tokio::test]
async fn background_model_delivery_only_waits_for_application_not_restart() {
    use crate::commands::config_apply;
    for delivered in ["active", "deferred"] {
        let mut renderer = Renderer::start().await;
        let initial = config_with_models(&["old"]);
        let latest = config_with_models(&["new"]);
        let state = state_with_runtime(&initial, &renderer).await;
        let lifecycle = state.runtime_operation.lock().await;
        {
            let _commit = state.config_write_lock.lock().await;
            *state.config.write().await = latest.clone();
            config_apply::enqueue(&state, false);
        }
        assert!(!runtime_config_requires_restart(&state, &latest).await);
        assert_eq!(
            crate::commands::runtime_status(&state).await.unwrap()["restartRequired"],
            false
        );
        drop(lifecycle);
        let attempt = renderer.next().await;
        assert_models(&attempt.catalog, &["new"]);
        attempt
            .reply
            .send(json!({"ok": true, "delivered": delivered}))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while config_apply::status(&state)["state"] == "pending" {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(config_apply::status(&state)["state"], "applied");
        assert!(!runtime_config_requires_restart(&state, &latest).await);
    }
}

#[tokio::test]
async fn background_apply_skips_renderer_for_unchanged_catalog() {
    use crate::commands::config_apply;
    let mut renderer = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let state = state_with_runtime(&initial, &renderer).await;
    {
        let _commit = state.config_write_lock.lock().await;
        state.config.write().await.user_scripts = vec!["// requires restart".into()];
        config_apply::enqueue(&state, false);
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = config_apply::status(&state);
            if result["state"] != "pending" {
                assert_eq!(result["state"], "restart_required");
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(renderer.attempts.try_recv().is_err());
    assert_eq!(
        crate::commands::runtime_status(&state).await.unwrap()["restartRequired"],
        true
    );
}

struct Renderer {
    url: String,
    attempts: mpsc::UnboundedReceiver<DeliveryAttempt>,
    task: tokio::task::JoinHandle<()>,
}

impl Renderer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (sender, attempts) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
                let request: Value =
                    serde_json::from_str(socket.next().await.unwrap().unwrap().to_text().unwrap())
                        .unwrap();
                assert_eq!(request["method"], "Runtime.evaluate");
                let expression = request["params"]["expression"].as_str().unwrap();
                let catalog = expression
                    .split_once("const expectedCatalog = ")
                    .unwrap()
                    .1
                    .split_once(";\n")
                    .unwrap()
                    .0;
                let (reply, receiver) = oneshot::channel();
                sender
                    .send(DeliveryAttempt {
                        catalog: serde_json::from_str(catalog).unwrap(),
                        reply,
                    })
                    .unwrap();
                let report = receiver.await.unwrap();
                socket
                    .send(Message::Text(
                        json!({
                            "id": request["id"],
                            "result": {"result": {"type": "string", "value": report.to_string()}},
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
            }
        });
        Self {
            url,
            attempts,
            task,
        }
    }

    async fn next(&mut self) -> DeliveryAttempt {
        tokio::time::timeout(Duration::from_secs(5), self.attempts.recv())
            .await
            .expect("模型目录应在限定时间内送达")
            .unwrap()
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn config_with_models(models: &[&str]) -> CodeyConfig {
    let mut profile = ProviderProfile::new("Relay");
    profile.id = "delivery-test".into();
    profile.base_url = "https://relay.example/v1".into();
    profile.api_key = "test-key".into();
    profile.normalize();
    CodeyConfig {
        local_router_enabled: true,
        active_profile_id: profile.id.clone(),
        selected_models_by_provider: BTreeMap::from([(
            profile.provider_id().to_string(),
            models.iter().map(|model| (*model).to_string()).collect(),
        )]),
        profiles: vec![profile],
        ..CodeyConfig::default()
    }
    .normalize()
}

fn assert_models(catalog: &Value, models: &[&str]) {
    assert_eq!(
        catalog["models"],
        json!(
            models
                .iter()
                .map(|model| format!("delivery-test/{model}"))
                .collect::<Vec<_>>()
        )
    );
}

async fn state_with_runtime(config: &CodeyConfig, renderer: &Renderer) -> Arc<AppState> {
    Arc::new(AppState {
        config: tokio::sync::RwLock::new(config.clone()),
        runtime: tokio::sync::Mutex::new(Some(Arc::new(CodeyRuntime::for_model_delivery_test(
            config.clone(),
            &renderer.url,
            None,
        )))),
        ..AppState::default()
    })
}

#[tokio::test]
async fn queued_delivery_uses_latest_config_and_catalog_reads_wait_for_commit() {
    let mut renderer = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let state = state_with_runtime(&initial, &renderer).await;
    let guard = state.model_delivery_lock.lock().await;
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);
    assert!(futures_util::poll!(reload.as_mut()).is_pending());
    let latest = config_with_models(&["old", "new"]);
    *state.config.write().await = latest.clone();
    drop(guard);

    let attempt = tokio::select! {
        _ = &mut reload => panic!("热更新必须等待渲染端确认"),
        attempt = renderer.next() => attempt,
    };
    assert_models(&attempt.catalog, &["old", "new"]);
    assert!(state.runtime_operation.try_lock().is_err());
    assert!(state.config_write_lock.try_lock().is_ok());
    assert!(state.config.try_write().is_ok());
    let catalog_read = state.bridge_request("/codex-model-catalog".into(), json!({}));
    tokio::pin!(catalog_read);
    assert!(futures_util::poll!(catalog_read.as_mut()).is_pending());

    attempt
        .reply
        .send(json!({"ok": true, "delivered": "active"}))
        .unwrap();
    assert!(reload.await.reloaded);
    assert_models(&catalog_read.await, &["old", "new"]);
    let runtime = state.runtime.lock().await.clone().unwrap();
    assert_eq!(runtime.applied_model_catalog_config().await, latest);
}

#[tokio::test]
async fn failed_delivery_restores_both_sides_and_retry_uses_saved_models() {
    let mut renderer = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let router = local_router::LocalRouter::start(&initial).await.unwrap();
    let routes = Arc::clone(&router.snapshot);
    let original_routes = routes.read().unwrap().clone();
    let state = state_with_runtime(&initial, &renderer).await;
    let runtime = Arc::new(CodeyRuntime::for_model_delivery_test(
        initial.clone(),
        &renderer.url,
        Some(router),
    ));
    *state.runtime.lock().await = Some(Arc::clone(&runtime));
    let latest = config_with_models(&["new"]);
    *state.config.write().await = latest.clone();
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);

    let attempt = tokio::select! {
        _ = &mut reload => panic!("热更新必须等待确认"),
        attempt = renderer.next() => attempt,
    };
    assert_models(&attempt.catalog, &["new"]);
    assert!(!Arc::ptr_eq(&routes.read().unwrap(), &original_routes));
    attempt
        .reply
        .send(json!({"ok": false, "error": "cache write failed"}))
        .unwrap();
    let rollback = tokio::select! {
        _ = &mut reload => panic!("失败后必须恢复渲染端目录"),
        attempt = renderer.next() => attempt,
    };
    assert_models(&rollback.catalog, &["old"]);
    assert!(Arc::ptr_eq(&routes.read().unwrap(), &original_routes));
    rollback.reply.send(json!({"ok": true})).unwrap();
    let outcome = reload.await;
    assert!(!outcome.reloaded);
    assert!(outcome.error.unwrap().contains("cache write failed"));
    assert_eq!(*state.config.read().await, latest);
    assert_eq!(runtime.applied_model_catalog_config().await, initial);
    assert_models(
        &runtime_renderer_model_catalog(&state).await.unwrap(),
        &["old"],
    );

    let retry = hot_reload_runtime_models(&state);
    tokio::pin!(retry);
    let attempt = tokio::select! {
        _ = &mut retry => panic!("重试应重新送达"),
        attempt = renderer.next() => attempt,
    };
    assert_models(&attempt.catalog, &["new"]);
    attempt
        .reply
        .send(json!({"ok": true, "delivered": "deferred"}))
        .unwrap();
    let outcome = retry.await;
    assert!(outcome.reloaded && outcome.deferred);
    assert_eq!(runtime.applied_model_catalog_config().await, latest);
}

#[tokio::test]
async fn reload_waits_for_runtime_replacement_without_holding_config_locks() {
    let mut renderer = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let state = state_with_runtime(&initial, &renderer).await;
    let old_runtime = state.runtime.lock().await.clone().unwrap();
    let lifecycle = state.runtime_operation.lock().await;
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);
    assert!(futures_util::poll!(reload.as_mut()).is_pending());
    assert!(state.model_delivery_lock.try_lock().is_ok());
    assert!(state.config_write_lock.try_lock().is_ok());
    let latest = config_with_models(&["new"]);
    *state.config.write().await = latest.clone();
    let replacement = Arc::new(CodeyRuntime::for_model_delivery_test(
        latest.clone(),
        &renderer.url,
        None,
    ));
    *state.runtime.lock().await = Some(Arc::clone(&replacement));
    drop(lifecycle);

    let attempt = tokio::select! {
        _ = &mut reload => panic!("应更新替换后的运行时"),
        attempt = renderer.next() => attempt,
    };
    assert_models(&attempt.catalog, &["new"]);
    attempt.reply.send(json!({"ok": true})).unwrap();
    assert!(reload.await.reloaded);
    assert_eq!(old_runtime.applied_model_catalog_config().await, initial);
    assert_eq!(replacement.applied_model_catalog_config().await, latest);
}

#[tokio::test]
async fn websocket_switch_hot_reloads_and_unleased_global_context_pins_only_custom_budgets() {
    let mut renderer = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let state = state_with_runtime(&initial, &renderer).await;
    let mut latest = config_with_models(&["old", "new"]);
    latest.profiles[0].supports_websockets = true;
    latest.stream_max_retries = 9;
    *state.config.write().await = latest;
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);
    let attempt = tokio::select! {
        _ = &mut reload => panic!("WS 开关与重试次数变更应直接随模型目录热更新"),
        attempt = renderer.next() => attempt,
    };
    assert_models(&attempt.catalog, &["old", "new"]);
    assert_eq!(attempt.catalog["stream_max_retries"], 9);
    assert_eq!(attempt.catalog["runtime_supports_websockets"], true);
    assert_eq!(
        attempt.catalog["model_metadata"][0]["prefer_websockets"],
        true
    );
    attempt.reply.send(json!({"ok": true})).unwrap();
    assert!(reload.await.reloaded);
    let runtime = state.runtime.lock().await.clone().unwrap();
    assert!(runtime.applied_model_catalog_config().await.profiles[0].supports_websockets);
    assert_eq!(
        runtime
            .applied_model_catalog_config()
            .await
            .stream_max_retries,
        9
    );
    assert_models(
        &runtime_renderer_model_catalog(&state).await.unwrap(),
        &["old", "new"],
    );

    // 未建立全局预算租约时：新增自定义单模型预算被固定回启动状态，但不阻止新增模型显示。
    let global = crate::codex_config::GlobalContextBudget::from_document(
        &"model_context_window = 128000".parse().unwrap(),
    );
    let unleased_runtime = Arc::new(
        CodeyRuntime::for_model_delivery_test(initial.clone(), &renderer.url, None)
            .with_global_context_budget_for_test(global, false),
    );
    let unleased_state = Arc::new(AppState {
        config: tokio::sync::RwLock::new(initial.clone()),
        runtime: tokio::sync::Mutex::new(Some(unleased_runtime)),
        ..Default::default()
    });
    let mut with_custom = config_with_models(&["old", "new"]);
    with_custom.model_context_by_provider.insert(
        "delivery-test".into(),
        BTreeMap::from([(
            "old".into(),
            crate::config::ModelContextConfig {
                context_window_tokens: 300_000,
                auto_compact_token_limit: None,
                reserve_output_tokens: None,
            },
        )]),
    );
    *unleased_state.config.write().await = with_custom;
    let reload = hot_reload_runtime_models(&unleased_state);
    tokio::pin!(reload);
    let attempt = tokio::select! {
        _ = &mut reload => panic!("未租约全局预算冲突不应阻止新增模型显示"),
        attempt = renderer.next() => attempt,
    };
    assert_models(&attempt.catalog, &["old", "new"]);
    attempt.reply.send(json!({"ok": true})).unwrap();
    assert!(reload.await.reloaded);
    let runtime = unleased_state.runtime.lock().await.clone().unwrap();
    assert!(
        runtime
            .applied_model_catalog_config()
            .await
            .model_context_by_provider
            .is_empty()
    );
    assert!(runtime.unleased_global_context_blocks_custom_budgets(
        &unleased_state.config.read().await.clone()
    ));
}

#[tokio::test]
async fn router_mode_change_does_not_publish_an_unapplied_catalog() {
    let renderer = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let state = state_with_runtime(&initial, &renderer).await;
    state.config.write().await.local_router_enabled = false;
    assert!(!hot_reload_runtime_models(&state).await.reloaded);
    assert_models(
        &runtime_renderer_model_catalog(&state).await.unwrap(),
        &["old"],
    );
}

#[tokio::test]
async fn renderer_replacement_retries_even_after_success_or_with_the_same_url() {
    for (old_success, same_url) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut original = Renderer::start().await;
        let mut replacement = Renderer::start().await;
        let initial = config_with_models(&["old"]);
        let latest = config_with_models(&["new"]);
        let state = state_with_runtime(&initial, &original).await;
        let runtime = state.runtime.lock().await.clone().unwrap();
        *state.config.write().await = latest.clone();
        let reload = hot_reload_runtime_models(&state);
        tokio::pin!(reload);
        let attempt = tokio::select! {
            _ = &mut reload => panic!("热更新必须等待旧页面响应"),
            attempt = original.next() => attempt,
        };
        let current = if same_url {
            &mut original
        } else {
            &mut replacement
        };
        tokio::time::timeout(
            Duration::from_secs(1),
            runtime.replace_model_delivery_target_for_test(&current.url),
        )
        .await
        .expect("CDP 等待期间不能阻止页面目标切换");
        attempt
            .reply
            .send(json!({"ok": old_success, "error": "old renderer", "delivered": "active"}))
            .unwrap();
        let retry = tokio::select! {
            _ = &mut reload => panic!("目标切换后必须向当前页面重新推送"),
            attempt = current.next() => attempt,
        };
        assert_models(&retry.catalog, &["new"]);
        assert_eq!(runtime.applied_model_catalog_config().await, initial);
        retry
            .reply
            .send(json!({"ok": true, "delivered": "deferred"}))
            .unwrap();
        let outcome = reload.await;
        assert!(outcome.reloaded && outcome.deferred);
        assert!(outcome.error.is_none());
        assert_eq!(runtime.applied_model_catalog_config().await, latest);
    }
}

#[tokio::test]
async fn repeated_renderer_replacement_is_bounded_and_reports_rollback_failure() {
    let mut original = Renderer::start().await;
    let mut replacement = Renderer::start().await;
    let mut current = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let latest = config_with_models(&["new"]);
    let state = state_with_runtime(&initial, &original).await;
    let runtime = state.runtime.lock().await.clone().unwrap();
    *state.config.write().await = latest.clone();
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);
    let attempt = tokio::select! {
        _ = &mut reload => panic!("应向原页面推送目录"),
        attempt = original.next() => attempt,
    };
    runtime
        .replace_model_delivery_target_for_test(&replacement.url)
        .await;
    attempt.reply.send(json!({"ok": true})).unwrap();
    let retry = tokio::select! {
        _ = &mut reload => panic!("应向替换后的页面重试"),
        attempt = replacement.next() => attempt,
    };
    assert_models(&retry.catalog, &["new"]);
    runtime
        .replace_model_delivery_target_for_test(&current.url)
        .await;
    retry.reply.send(json!({"ok": true})).unwrap();
    let rollback = tokio::select! {
        _ = &mut reload => panic!("连续目标切换后应恢复原目录"),
        attempt = current.next() => attempt,
    };
    assert_models(&rollback.catalog, &["old"]);
    rollback
        .reply
        .send(json!({"ok": false, "error": "rollback rejected"}))
        .unwrap();
    let outcome = reload.await;
    assert!(!outcome.reloaded);
    let error = outcome.error.unwrap();
    assert!(error.contains("页面连续重连"));
    assert!(error.contains("恢复原模型列表失败"));
    assert!(error.contains("rollback rejected"));
    assert_eq!(runtime.applied_model_catalog_config().await, initial);
    assert_eq!(*state.config.read().await, latest);
}

#[tokio::test]
async fn rollback_follows_renderer_replacement() {
    let mut original = Renderer::start().await;
    let mut replacement = Renderer::start().await;
    let initial = config_with_models(&["old"]);
    let state = state_with_runtime(&initial, &original).await;
    let runtime = state.runtime.lock().await.clone().unwrap();
    *state.config.write().await = config_with_models(&["new"]);
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);
    let attempt = tokio::select! {
        _ = &mut reload => panic!("应推送新目录"),
        attempt = original.next() => attempt,
    };
    attempt
        .reply
        .send(json!({"ok": false, "error": "delivery rejected"}))
        .unwrap();
    let rollback = tokio::select! {
        _ = &mut reload => panic!("应恢复原目录"),
        attempt = original.next() => attempt,
    };
    assert_models(&rollback.catalog, &["old"]);
    runtime
        .replace_model_delivery_target_for_test(&replacement.url)
        .await;
    rollback
        .reply
        .send(json!({"ok": false, "error": "old renderer closed"}))
        .unwrap();
    let retry = tokio::select! {
        _ = &mut reload => panic!("恢复目录也应使用当前页面目标"),
        attempt = replacement.next() => attempt,
    };
    assert_models(&retry.catalog, &["old"]);
    retry.reply.send(json!({"ok": true})).unwrap();
    let outcome = reload.await;
    assert!(!outcome.reloaded);
    let error = outcome.error.unwrap();
    assert!(error.contains("delivery rejected"));
    assert!(!error.contains("恢复原模型列表失败"));
    assert_eq!(runtime.applied_model_catalog_config().await, initial);
}

fn official_profile(id: &str, account_id: Option<&str>) -> ProviderProfile {
    let mut profile = ProviderProfile::new("Official");
    profile.id = id.into();
    profile.official_account = true;
    profile.official_account_id = account_id.map(str::to_string);
    profile
}

#[test]
fn official_send_bypass_lists_only_accounts_other_than_the_session() {
    let session = crate::config::official_profile_id("acc-session");
    let other = crate::config::official_profile_id("acc-other");
    let mut config = config_with_models(&[]);
    config.profiles = vec![
        official_profile(&session, Some("acc-session")),
        official_profile(&other, Some("acc-other")),
        official_profile(crate::config::DERIVED_OFFICIAL_PROFILE_ID, None),
        ProviderProfile::new("ThirdParty"),
    ];
    assert_eq!(
        bypassed_official_provider_ids(&config, Some("acc-session"), Some("acc-session")),
        vec![other]
    );
}

#[test]
fn official_send_bypass_tracks_the_current_default_account() {
    let session = crate::config::official_profile_id("acc-a");
    let switched = crate::config::official_profile_id("acc-b");
    let mut config = config_with_models(&[]);
    config.profiles = vec![
        official_profile(&session, Some("acc-a")),
        official_profile(&switched, Some("acc-b")),
        official_profile(crate::config::DERIVED_OFFICIAL_PROFILE_ID, None),
    ];
    assert_eq!(
        bypassed_official_provider_ids(&config, Some("acc-a"), Some("acc-b")),
        vec![
            switched.clone(),
            crate::config::DERIVED_OFFICIAL_PROFILE_ID.to_string()
        ]
    );
    assert_eq!(
        bypassed_official_provider_ids(&config, Some("acc-a"), Some("acc-a")),
        vec![switched]
    );
}

#[test]
fn official_send_bypass_requires_a_session_account() {
    let mut config = config_with_models(&[]);
    config.profiles = vec![official_profile(
        &crate::config::official_profile_id("acc-b"),
        Some("acc-b"),
    )];
    assert!(bypassed_official_provider_ids(&config, None, Some("acc-b")).is_empty());
}

#[tokio::test]
async fn official_send_bypass_stays_empty_without_router_or_runtime() {
    let mut config = config_with_models(&[]);
    config.profiles = vec![official_profile(
        &crate::config::official_profile_id("acc-b"),
        Some("acc-b"),
    )];
    config.local_router_enabled = false;
    let state = Arc::new(AppState::default());
    assert!(
        official_send_bypass_provider_ids(&state, &config)
            .await
            .is_empty()
    );
    config.local_router_enabled = true;
    assert!(
        official_send_bypass_provider_ids(&state, &config)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn hot_reload_updates_runtime_catalog_pointer_and_rolls_back_on_failure() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("codex-home");
    let shared_catalog = home.join(model_catalog::relative_path());
    std::fs::create_dir_all(shared_catalog.parent().unwrap()).unwrap();
    let pointer_file = temp.path().join("runtime-model-catalog");
    let active_json = temp.path().join("runtime-active-model-catalog.json");

    let initial = config_with_models(&["old"]);
    let shared_bytes = serde_json::to_vec(&json!({
        "models": [
            {
                "slug": "delivery-test/old",
                "description": "test",
                "base_instructions": "test",
                "prefer_websockets": false,
                "context_window": 272000
            },
            {
                "slug": "delivery-test/new",
                "description": "test",
                "base_instructions": "test",
                "prefer_websockets": false,
                "context_window": 400000
            }
        ]
    }))
    .unwrap();
    std::fs::write(&shared_catalog, &shared_bytes).unwrap();

    let mut renderer = Renderer::start().await;
    let runtime = Arc::new(
        CodeyRuntime::for_model_delivery_test(initial.clone(), &renderer.url, None)
            .with_runtime_catalog_sync_for_test(
                home.clone(),
                pointer_file.clone(),
                active_json.clone(),
            ),
    );
    let state = Arc::new(AppState {
        config: tokio::sync::RwLock::new(initial.clone()),
        runtime: tokio::sync::Mutex::new(Some(runtime)),
        ..Default::default()
    });

    // 新增模型同时开启 WS 与调整 stream_max_retries：运行期目录副本投影 prefer_websockets=true，指针写入 Provider 覆盖，不改写共享目录。
    let mut latest = config_with_models(&["old", "new"]);
    latest.profiles[0].supports_websockets = true;
    latest.stream_max_retries = 9;
    *state.config.write().await = latest;
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);
    let attempt = tokio::select! {
        attempt = renderer.next() => attempt,
        _ = &mut reload => panic!("expected renderer update"),
    };
    assert_models(&attempt.catalog, &["old", "new"]);
    attempt.reply.send(json!({"ok": true})).unwrap();
    assert!(reload.await.reloaded);

    let pointer: crate::codex_startup_patch::RuntimeModelCatalogPointer =
        serde_json::from_slice(&std::fs::read(&pointer_file).unwrap()).unwrap();
    assert!(pointer.hot_reloaded);
    assert_eq!(pointer.path.as_deref(), active_json.to_str());
    assert_eq!(pointer.supports_websockets, Some(true));
    assert_eq!(pointer.stream_max_retries, Some(9));
    let active_bytes_after_first = std::fs::read(&active_json).unwrap();
    let active_catalog: Value = serde_json::from_slice(&active_bytes_after_first).unwrap();
    assert_eq!(active_catalog["models"][0]["prefer_websockets"], true);
    assert_eq!(active_catalog["models"][1]["prefer_websockets"], true);
    assert_eq!(
        std::fs::read(&shared_catalog).unwrap(),
        shared_bytes,
        "热更新运行期副本不得覆盖共享模型目录"
    );

    // 第二次热更新同样触发投影覆写 active_json（开启 WS 但只选中 old，使 new 的 prefer_websockets 变为 false），
    // 渲染器拒绝刷新时必须同时回滚目录指针和 active_json 原文件内容。
    let mut next_config = config_with_models(&["old"]);
    next_config.profiles[0].supports_websockets = true;
    next_config.stream_max_retries = 3;
    *state.config.write().await = next_config;
    let failed = hot_reload_runtime_models(&state);
    tokio::pin!(failed);
    let attempt2 = tokio::select! {
        attempt = renderer.next() => attempt,
        _ = &mut failed => panic!("expected second renderer update"),
    };
    attempt2
        .reply
        .send(json!({"ok": false, "error": "reject"}))
        .unwrap();
    let rollback = tokio::select! {
        attempt = renderer.next() => attempt,
        _ = &mut failed => panic!("expected rollback update"),
    };
    rollback.reply.send(json!({"ok": true})).unwrap();
    assert!(failed.await.error.is_some());
    let restored: crate::codex_startup_patch::RuntimeModelCatalogPointer =
        serde_json::from_slice(&std::fs::read(&pointer_file).unwrap()).unwrap();
    assert_eq!(restored, pointer);
    assert_eq!(
        std::fs::read(&active_json).unwrap(),
        active_bytes_after_first,
        "回滚时必须恢复被第二次失败热更新覆写的 runtime-active-model-catalog.json"
    );
}

#[tokio::test]
async fn single_official_builtin_catalog_mode_does_not_inject_shared_catalog_on_retries_reload() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("codex-home");
    let shared_catalog = home.join(model_catalog::relative_path());
    std::fs::create_dir_all(shared_catalog.parent().unwrap()).unwrap();
    let pointer_file = temp.path().join("runtime-model-catalog");
    let active_json = temp.path().join("runtime-active-model-catalog.json");

    // 磁盘存在兼容目录文件（且不含 400k 默认值），但单官方内置目录模式启动时未注入 Codey 目录。
    std::fs::write(
        &shared_catalog,
        serde_json::to_vec(&json!({
            "models": [{
                "slug": "gpt-5.4",
                "description": "test",
                "base_instructions": "test",
                "context_window": 272000
            }]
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
        profiles: vec![official],
        selected_models_by_provider: BTreeMap::from([("openai".into(), vec!["gpt-5.4".into()])]),
        upstream_models_by_provider: BTreeMap::from([("openai".into(), vec!["gpt-5.4".into()])]),
        ..CodeyConfig::default()
    };
    assert!(initial.uses_builtin_official_model_catalog());

    let mut updated = initial.clone();
    updated.stream_max_retries = initial.stream_max_retries + 2;

    let runtime = CodeyRuntime::for_model_delivery_test(initial, "", None)
        .with_runtime_catalog_sync_for_test(home, pointer_file.clone(), active_json);
    let swap = runtime
        .sync_active_runtime_model_catalog(temp.path(), &updated)
        .await
        .unwrap();
    assert!(swap.is_some());

    let pointer: crate::codex_startup_patch::RuntimeModelCatalogPointer =
        serde_json::from_slice(&std::fs::read(&pointer_file).unwrap()).unwrap();
    assert_eq!(
        pointer.path, None,
        "单官方内置目录模式不得强行注入磁盘共享目录"
    );
    assert!(!pointer.hot_reloaded);
    assert_eq!(pointer.stream_max_retries, Some(updated.stream_max_retries));
    assert!(!runtime.missing_runtime_model_catalog_requires_restart(&updated));

    // 当切换到需要 Codey 目录的配置但当前无生效目录时，应标记需要重启。
    let third_party = config_with_models(&["m1"]);
    assert!(runtime.missing_runtime_model_catalog_requires_restart(&third_party));
}

#[tokio::test]
async fn hot_reload_if_changed_skips_unrelated_config_and_reprojects_unapplied_budgets() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("codex-home");
    let shared_catalog = home.join(model_catalog::relative_path());
    std::fs::create_dir_all(shared_catalog.parent().unwrap()).unwrap();
    let pointer_file = temp.path().join("runtime-model-catalog");
    let active_json = temp.path().join("runtime-active-model-catalog.json");

    let initial = config_with_models(&["old"]);
    let startup_catalog = json!({
        "models": [{
            "slug": "delivery-test/old",
            "description": "test",
            "base_instructions": "test",
            "prefer_websockets": false,
            "context_window": 272000,
            "max_context_window": 272000,
            "auto_compact_token_limit": 244800,
            "effective_context_window_percent": 95,
            "supported_reasoning_levels": [{"effort": "low", "description": "low"}, {"effort": "high", "description": "high"}],
            "codey_reasoning_base": {
                "supported_reasoning_levels": [{"effort": "medium", "description": "medium"}]
            },
            "codey_context_base": {
                "context_window": 272000,
                "max_context_window": 272000,
                "auto_compact_token_limit": 244800,
                "effective_context_window_percent": 95
            }
        }]
    });
    let startup_bytes = serde_json::to_vec_pretty(&startup_catalog).unwrap();
    std::fs::write(&shared_catalog, &startup_bytes).unwrap();
    std::fs::write(&active_json, &startup_bytes).unwrap();
    crate::codex_startup_patch::write_runtime_model_catalog_pointer_to(
        &pointer_file,
        Some(&active_json),
        false,
    )
    .unwrap();

    let mut renderer = Renderer::start().await;
    let global = crate::codex_config::GlobalContextBudget::from_document(
        &"model_context_window = 128000".parse().unwrap(),
    );
    let runtime = Arc::new(
        CodeyRuntime::for_model_delivery_test(initial.clone(), &renderer.url, None)
            .with_global_context_budget_for_test(global, false)
            .with_runtime_catalog_sync_for_test(
                home.clone(),
                pointer_file.clone(),
                active_json.clone(),
            ),
    );
    let state = Arc::new(AppState {
        config: tokio::sync::RwLock::new(initial.clone()),
        runtime: tokio::sync::Mutex::new(Some(Arc::clone(&runtime))),
        ..Default::default()
    });

    // 1) 无关设置变化走 hot_reload_runtime_models_locked(skip_unchanged=true) 时，不得改写指针或把 hot_reloaded 置为 true。
    let mut unrelated = initial.clone();
    unrelated.hide_full_access_warning = !initial.hide_full_access_warning;
    *state.config.write().await = unrelated.clone();
    let outcome = hot_reload_runtime_models_locked(&state, true).await;
    assert!(!outcome.reloaded);
    assert!(outcome.error.is_none());
    let pointer_after_unrelated: crate::codex_startup_patch::RuntimeModelCatalogPointer =
        serde_json::from_slice(&std::fs::read(&pointer_file).unwrap()).unwrap();
    assert!(!pointer_after_unrelated.hot_reloaded);
    assert_eq!(std::fs::read(&active_json).unwrap(), startup_bytes);

    // 2) 共享目录被写入未建立租约的单模型预算（500k），热更新时必须按 delivered 重投影回退并保留自定义推理档位。
    let mut polluted_shared = startup_catalog.clone();
    polluted_shared["models"][0]["context_window"] = json!(500_000);
    polluted_shared["models"][0]["max_context_window"] = json!(500_000);
    polluted_shared["models"][0]["auto_compact_token_limit"] = json!(450_000);
    polluted_shared["models"][0]["codey_context_source"] = json!("user_declared");
    std::fs::write(
        &shared_catalog,
        serde_json::to_vec_pretty(&polluted_shared).unwrap(),
    )
    .unwrap();

    let mut with_unleased_custom = config_with_models(&["old", "new"]);
    with_unleased_custom.model_context_by_provider.insert(
        "delivery-test".into(),
        BTreeMap::from([(
            "old".into(),
            crate::config::ModelContextConfig {
                context_window_tokens: 500_000,
                auto_compact_token_limit: Some(450_000),
                reserve_output_tokens: None,
            },
        )]),
    );
    *state.config.write().await = with_unleased_custom;
    let reload = hot_reload_runtime_models(&state);
    tokio::pin!(reload);
    let attempt = tokio::select! {
        attempt = renderer.next() => attempt,
        _ = &mut reload => panic!("expected renderer update"),
    };
    attempt.reply.send(json!({"ok": true})).unwrap();
    assert!(reload.await.reloaded);

    let active_after: Value =
        serde_json::from_slice(&std::fs::read(&active_json).unwrap()).unwrap();
    assert_eq!(
        active_after["models"][0]["context_window"], 128_000,
        "未建立全局租约时，共享目录中待重启的 500k 预算不得泄漏到运行期活动目录"
    );
    assert!(
        active_after["models"][0]["auto_compact_token_limit"]
            .as_i64()
            .unwrap()
            < 128_000,
        "全局窗口覆写后 auto_compact_token_limit 必须同步按比例缩小"
    );
    assert_eq!(
        active_after["models"][0]["supported_reasoning_levels"],
        json!([{"effort": "low", "description": "low"}, {"effort": "high", "description": "high"}]),
        "上下文重投影不得回退自定义 supported_reasoning_levels"
    );
}
