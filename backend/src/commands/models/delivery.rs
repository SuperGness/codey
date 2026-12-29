use super::*;

#[derive(Default)]
pub(crate) struct ModelHotReloadOutcome {
    pub(crate) reloaded: bool,
    pub(crate) deferred: bool,
    pub(crate) error: Option<String>,
    pub(crate) config_apply: Option<Value>,
}

impl ModelHotReloadOutcome {
    pub(crate) fn queued(state: &Arc<AppState>, reconcile: bool) -> Self {
        Self {
            config_apply: Some(super::super::config_apply::enqueue(state, reconcile)),
            ..Self::default()
        }
    }
    fn failed(error: impl Into<String>) -> Self {
        Self {
            error: Some(error.into()),
            ..Self::default()
        }
    }

    pub(crate) fn add_to_response(self, mut response: Value) -> Value {
        if let Some(object) = response.as_object_mut() {
            if let Some(status) = self.config_apply {
                object.insert("configApply".into(), status);
            }
            object.insert("modelHotReloaded".into(), Value::Bool(self.reloaded));
            if self.deferred {
                object.insert("modelHotReloadDeferred".into(), Value::Bool(true));
            }
            if let Some(error) = self.error {
                object.insert("modelHotReloadError".into(), Value::String(error));
            }
        }
        response
    }
}

pub(crate) fn model_catalog_config_for_runtime<'a>(
    current: &'a CodeyConfig,
    runtime_applied: Option<&'a CodeyConfig>,
    applied_catalog: Option<&'a CodeyConfig>,
) -> &'a CodeyConfig {
    applied_catalog.or(runtime_applied).unwrap_or(current)
}

pub(crate) async fn runtime_renderer_model_catalog(state: &Arc<AppState>) -> Result<Value, String> {
    let _delivery = state.model_delivery_lock.lock().await;
    let runtime = state.runtime.lock().await.clone();
    let applied = match runtime.as_ref() {
        Some(runtime) => Some(runtime.applied_model_catalog_config().await),
        None => None,
    };
    let current = state.config.read().await.clone();
    let config = model_catalog_config_for_runtime(
        &current,
        runtime.as_ref().map(|runtime| &runtime.applied_config),
        applied.as_ref(),
    );
    let mut catalog = renderer_catalog_with_official_send_bypass(state, config).await?;
    if let Some(runtime) = runtime.as_ref() {
        runtime.pin_renderer_context_budgets(&mut catalog, config);
    }
    Ok(catalog)
}

/// 绑定到其他官方账号的线路不受会话额度快照约束。运行中的 Codex 会话按
/// 启动时的登录身份刷新额度；切换默认账号后这些线路的凭据已经换掉，
/// 页面发送判断据此放行。跟随默认账号的线路按当前默认账号计算。
pub(crate) async fn official_send_bypass_provider_ids(
    state: &Arc<AppState>,
    config: &CodeyConfig,
) -> Vec<String> {
    if !config.local_router_enabled {
        return Vec::new();
    }
    let Some(runtime) = state.runtime.lock().await.clone() else {
        return Vec::new();
    };
    let session_account = runtime.session_official_account_id().await;
    let default_account = super::super::header_official_account_id(state).await;
    bypassed_official_provider_ids(
        config,
        session_account.as_deref(),
        default_account.as_deref(),
    )
}

fn bypassed_official_provider_ids(
    config: &CodeyConfig,
    session_account: Option<&str>,
    default_account: Option<&str>,
) -> Vec<String> {
    let Some(session) = session_account else {
        return Vec::new();
    };
    config
        .profiles
        .iter()
        .filter(|profile| profile.official_account)
        .filter(|profile| {
            let bound =
                official_models_account_id(profile).or_else(|| default_account.map(str::to_string));
            bound.as_deref().is_some_and(|bound| bound != session)
        })
        .map(|profile| profile.provider_id().to_string())
        .filter(|provider_id| !provider_id.is_empty())
        .collect()
}

pub(crate) async fn renderer_catalog_with_official_send_bypass(
    state: &Arc<AppState>,
    config: &CodeyConfig,
) -> Result<Value, String> {
    let mut catalog = current_renderer_model_catalog_async(config.clone()).await?;
    let provider_ids = official_send_bypass_provider_ids(state, config).await;
    if !provider_ids.is_empty() {
        catalog["official_send_bypass_provider_ids"] = json!(provider_ids);
    }
    Ok(catalog)
}

async fn refresh_current_renderer(
    runtime: &crate::launcher::CodeyRuntime,
    catalog: &Value,
) -> Result<cdp::ModelWhitelistRefresh, String> {
    let mut websocket_url = runtime.renderer_websocket_url().await;
    for _ in 0..2 {
        let result = cdp::refresh_model_whitelist(&websocket_url, catalog).await;
        let current_url = runtime.renderer_websocket_url().await;
        if Arc::ptr_eq(&websocket_url, &current_url) {
            return result.map_err(|error| format!("{error:#}"));
        }
        websocket_url = current_url;
    }
    Err("模型列表更新期间页面连续重连，请重试同步".into())
}

pub(crate) async fn hot_reload_runtime_models(state: &Arc<AppState>) -> ModelHotReloadOutcome {
    let _runtime_operation = state.runtime_operation.lock().await;
    hot_reload_runtime_models_locked(state, false).await
}

pub(crate) async fn hot_reload_runtime_models_locked(
    state: &Arc<AppState>,
    skip_unchanged: bool,
) -> ModelHotReloadOutcome {
    hot_reload_runtime_models_inner(state, None, skip_unchanged).await
}

/// 使用调用方锁定的配置快照执行模型热更新，避免跨锁重读新版配置导致新旧版本交错覆盖。
pub(crate) async fn hot_reload_runtime_models_for_config_locked(
    state: &Arc<AppState>,
    config: &CodeyConfig,
    skip_unchanged: bool,
) -> ModelHotReloadOutcome {
    hot_reload_runtime_models_inner(state, Some(config), skip_unchanged).await
}

async fn hot_reload_runtime_models_inner(
    state: &Arc<AppState>,
    pinned_config: Option<&CodeyConfig>,
    skip_unchanged: bool,
) -> ModelHotReloadOutcome {
    let _delivery = state.model_delivery_lock.lock().await;
    if state.is_shutting_down() {
        return ModelHotReloadOutcome::default();
    }
    let Some(runtime) = state.runtime.lock().await.clone() else {
        return ModelHotReloadOutcome::default();
    };
    let owned_config;
    let config = match pinned_config {
        Some(cfg) => cfg,
        None => {
            owned_config = state.config.read().await.clone();
            &owned_config
        }
    };
    if runtime.applied_config.local_router_enabled != config.local_router_enabled {
        return ModelHotReloadOutcome::default();
    }
    let mut delivered =
        if runtime_supports_current_routes_for_hot_reload(&runtime.applied_config, config) {
            config.clone()
        } else {
            config_with_launch_pinned_transport(&runtime.applied_config, config)
        };
    if runtime.unleased_global_context_blocks_custom_budgets(&delivered) {
        delivered.model_context_by_provider =
            runtime.applied_config.model_context_by_provider.clone();
    }
    let mut expected_catalog =
        match renderer_catalog_with_official_send_bypass(state, &delivered).await {
            Ok(catalog) => catalog,
            Err(error) => return ModelHotReloadOutcome::failed(error),
        };
    runtime.apply_renderer_context_budgets(&mut expected_catalog, &delivered);
    let previous = runtime.applied_model_catalog_config().await;
    let router_swap = if delivered.local_router_enabled {
        match runtime.sync_local_router_routes(&delivered) {
            Ok(swap) => swap,
            Err(error) => return ModelHotReloadOutcome::failed(format!("{error:#}")),
        }
    } else {
        None
    };
    let runtime_catalog_changed =
        catalog_refresh::runtime_catalog_inputs_changed(&previous, &delivered)
            || previous.user_catalog_speed_overrides() != delivered.user_catalog_speed_overrides()
            || previous.stream_max_retries != delivered.stream_max_retries
            || previous.stream_retry_status_codes != delivered.stream_retry_status_codes
            || previous.runtime_supports_websockets() != delivered.runtime_supports_websockets();
    if skip_unchanged
        && !runtime_catalog_changed
        && let Ok(mut previous_catalog) =
            renderer_catalog_with_official_send_bypass(state, &previous).await
        && {
            runtime.pin_renderer_context_budgets(&mut previous_catalog, &previous);
            previous_catalog == expected_catalog
        }
    {
        runtime.mark_model_config_applied(&delivered).await;
        return ModelHotReloadOutcome::default();
    }
    let catalog_pointer_swap = if delivered.local_router_enabled {
        match runtime
            .sync_active_runtime_model_catalog(codex_home(), &delivered)
            .await
        {
            Ok(previous_pointer) => previous_pointer,
            Err(error) => {
                if let Some(swap) = router_swap {
                    runtime.revert_local_router_routes(swap);
                }
                return ModelHotReloadOutcome::failed(format!("{error:#}"));
            }
        }
    } else {
        None
    };
    match refresh_current_renderer(&runtime, &expected_catalog).await {
        Ok(refresh) => {
            runtime.mark_model_config_applied(&delivered).await;
            ModelHotReloadOutcome {
                reloaded: true,
                deferred: refresh.deferred,
                error: None,
                config_apply: None,
            }
        }
        Err(error) => {
            if let Some(previous_pointer) = catalog_pointer_swap {
                runtime
                    .restore_active_runtime_model_catalog(previous_pointer)
                    .await;
            }
            if let Some(swap) = router_swap {
                runtime.revert_local_router_routes(swap);
            }
            let rollback = match renderer_catalog_with_official_send_bypass(state, &previous).await
            {
                Ok(mut catalog) => {
                    runtime.pin_renderer_context_budgets(&mut catalog, &previous);
                    refresh_current_renderer(&runtime, &catalog)
                        .await
                        .map(|_| ())
                }
                Err(error) => Err(error),
            };
            let error = match rollback {
                Ok(()) => error,
                Err(rollback_error) => {
                    format!("{error}；恢复原模型列表失败：{rollback_error}")
                }
            };
            error_log::record_failure(
                "patch_verification_failed",
                "refresh_model_whitelist",
                error.clone(),
                json!({
                    "modelCount": expected_catalog.get("models").and_then(Value::as_array).map(Vec::len),
                    "websocketUrl": runtime.renderer_websocket_url().await,
                }),
            );
            ModelHotReloadOutcome::failed(error)
        }
    }
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
