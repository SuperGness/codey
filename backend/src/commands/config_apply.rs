//! Persisting settings must never wait for renderer delivery or the lifecycle lock.
use super::*;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ConfigApplyStatus {
    #[default]
    None,
    Pending {
        revision: u64,
    },
    Saved {
        revision: u64,
    },
    Applied {
        revision: u64,
    },
    RestartRequired {
        revision: u64,
    },
    Failed {
        revision: u64,
        error: String,
    },
}

impl ConfigApplyStatus {
    fn to_value(&self) -> Value {
        match self {
            Self::None => Value::Null,
            Self::Pending { revision } => json!({ "revision": revision, "state": "pending" }),
            Self::Saved { revision } => json!({ "revision": revision, "state": "saved" }),
            Self::Applied { revision } => json!({ "revision": revision, "state": "applied" }),
            Self::RestartRequired { revision } => {
                json!({ "revision": revision, "state": "restart_required" })
            }
            Self::Failed { revision, error } => {
                json!({ "revision": revision, "state": "failed", "error": error })
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ApplyQueue {
    revision: u64,
    running: bool,
    reconcile: bool,
    status: ConfigApplyStatus,
}

fn is_current_revision(state: &AppState, revision: u64) -> bool {
    state
        .config_apply
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .revision
        == revision
}

pub(super) fn status(state: &AppState) -> Value {
    state
        .config_apply
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .status
        .to_value()
}

/// Called only after a successful launch while holding runtime_operation.
pub(super) async fn confirm_launch(state: &AppState, launched_config: &CodeyConfig) {
    let _commit = state.config_write_lock.lock().await;
    if *state.config.read().await != *launched_config {
        return;
    }
    let mut queue = state.config_apply.lock().unwrap_or_else(|e| e.into_inner());
    if !queue.running
        && !matches!(
            queue.status,
            ConfigApplyStatus::None | ConfigApplyStatus::Applied { .. }
        )
    {
        // A launch resolves an earlier terminal result. Advance the revision so
        // clients can accept it without allowing stale terminal replies to win.
        queue.revision += 1;
        queue.status = ConfigApplyStatus::Applied {
            revision: queue.revision,
        };
    }
}

/// Call while holding config_write_lock, so revisions follow persistence order.
pub(super) fn enqueue(state: &Arc<AppState>, reconcile: bool) -> Value {
    let mut queue = state.config_apply.lock().unwrap_or_else(|e| e.into_inner());
    queue.revision += 1;
    queue.reconcile |= reconcile;
    queue.status = ConfigApplyStatus::Pending {
        revision: queue.revision,
    };
    if !queue.running {
        if let Some(handle) = state.runtime_handle.as_ref() {
            queue.running = true;
            let state = state.clone();
            handle.spawn(async move { run(state).await });
        } else {
            queue.status = ConfigApplyStatus::Failed {
                revision: queue.revision,
                error: "配置已保存，后台应用服务不可用，请重启 Codey".to_string(),
            };
        }
    }
    queue.status.to_value()
}

async fn run(state: Arc<AppState>) {
    loop {
        // Take the lifecycle lock before selecting work: a burst of saves during
        // startup becomes one delivery of the latest persisted configuration.
        let restart_settled = state.restart_settled.notified();
        tokio::pin!(restart_settled);
        restart_settled.as_mut().enable();
        let _lifecycle = state.runtime_operation.lock().await;
        if state.restart_in_progress.load(Ordering::Acquire) && !state.is_shutting_down() {
            drop(_lifecycle);
            restart_settled.await;
            continue;
        }
        let (revision, reconcile, config) = {
            let _commit = state.config_write_lock.lock().await;
            let config = state.config.read().await.clone();
            let mut queue = state.config_apply.lock().unwrap_or_else(|e| e.into_inner());
            (queue.revision, std::mem::take(&mut queue.reconcile), config)
        };
        let result = apply(&state, revision, &config, reconcile).await;
        let mut queue = state.config_apply.lock().unwrap_or_else(|e| e.into_inner());
        if queue.revision == revision {
            queue.status = result;
            queue.running = false;
            return;
        }
        // A newer save must still reconcile changes requested by this delivery.
        queue.reconcile |= reconcile;
    }
}

async fn apply(
    state: &Arc<AppState>,
    revision: u64,
    config: &CodeyConfig,
    reconcile: bool,
) -> ConfigApplyStatus {
    if state.is_shutting_down() {
        return ConfigApplyStatus::Saved { revision };
    }
    sync_waiting_webhook_watcher(state).await;
    sync_wechat_claw_service(state).await;
    let Some(runtime) = state.runtime.lock().await.clone() else {
        return ConfigApplyStatus::Saved { revision };
    };
    let models = models::hot_reload_runtime_models_for_config_locked(state, config, true).await;
    if !is_current_revision(state, revision) {
        return ConfigApplyStatus::Pending { revision };
    }
    if models.error.is_none()
        && let Err(error) = crate::codex_startup_patch::write_runtime_misc_model(
            config.misc_model_catalog_id().as_deref(),
        )
    {
        error_log::record_failure(
            "config_apply_misc_model_failed",
            "write_runtime_misc_model",
            format!("{error:#}"),
            json!({ "revision": revision }),
        );
    }
    let logs = hot_reload_runtime_request_log_locked(state, config).await;
    if !is_current_revision(state, revision) {
        return ConfigApplyStatus::Pending { revision };
    }
    let has_routable_subagent_models =
        !config.local_router_enabled || !config.runtime_model_targets().is_empty();
    let subagents = if config.subagent_optimization
        && has_routable_subagent_models
        && (reconcile || !runtime.applied_subagent_config().await.matches(config))
    {
        hot_reload_runtime_subagent_config_locked(state, config).await
    } else {
        SubagentHotReloadOutcome::default()
    };
    if let Some(error) = models.error.as_deref().or(logs.error()).or_else(|| {
        (subagents.status != SubagentHotReloadStatus::PendingRestart)
            .then(|| subagents.error())
            .flatten()
    }) {
        error_log::record_failure(
            "config_apply_failed",
            "apply_saved_config",
            error.to_string(),
            json!({ "revision": revision }),
        );
        return ConfigApplyStatus::Failed {
            revision,
            error: error.to_string(),
        };
    }
    if subagents.requires_restart() || runtime_config_requires_restart(state, config).await {
        return ConfigApplyStatus::RestartRequired { revision };
    }
    let models = runtime.applied_model_config().await;
    let subagents = runtime.applied_subagent_config().await;
    if !models.matches(config)
        || (has_routable_subagent_models
            && (runtime.applied_config.subagent_optimization || config.subagent_optimization)
            && !subagents.matches(config))
    {
        return ConfigApplyStatus::Failed {
            revision,
            error: "配置已保存，但当前 Codex 实例尚未完成热更新；可重新应用配置".to_string(),
        };
    }
    ConfigApplyStatus::Applied { revision }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn settled(state: &AppState) -> Value {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let value = status(state);
                if value["state"] != "pending" {
                    return value;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("background configuration application should settle")
    }

    #[tokio::test]
    async fn save_and_route_toggle_return_while_launch_holds_lifecycle_lock() {
        let directory = tempfile::tempdir().unwrap();
        let initial = CodeyConfig::default();
        let state = Arc::new(AppState {
            store: ConfigStore::new(directory.path().join("config.json")),
            config: RwLock::new(initial.clone()),
            ..AppState::default()
        });
        let lifecycle = state.runtime_operation.lock().await;
        let saved =
            tokio::time::timeout(Duration::from_secs(3), save_codey_config(&state, initial))
                .await
                .expect("saving must not wait for startup")
                .unwrap();
        assert_eq!(saved["configApply"]["state"], "pending");
        assert_eq!(saved["modelHotReloaded"], false);
        let config = state.config.read().await.clone();
        let route = config.profiles[0].id.clone();
        let toggled = tokio::time::timeout(
            Duration::from_secs(3),
            models::set_route_enabled(&state, route, false, config.settings_revision),
        )
        .await
        .expect("route toggling must not wait for startup")
        .unwrap();
        assert_eq!(toggled["configApply"]["state"], "pending");
        let runtime_status = tokio::time::timeout(Duration::from_secs(3), runtime_status(&state))
            .await
            .expect("status polling must not wait for startup")
            .unwrap();
        assert_eq!(
            runtime_status["configApply"]["revision"],
            toggled["configApply"]["revision"]
        );
        assert!(
            toggled["configApply"]["revision"].as_u64().unwrap()
                > saved["configApply"]["revision"].as_u64().unwrap()
        );
        assert_eq!(state.store.load().unwrap(), *state.config.read().await);
        drop(lifecycle);
        let result = settled(&state).await;
        assert_eq!(result["state"], "saved");
        assert_eq!(result["revision"], toggled["configApply"]["revision"]);
    }

    #[tokio::test]
    async fn unavailable_worker_reports_failure_and_shutdown_reports_saved() {
        let unavailable = Arc::new(AppState {
            runtime_handle: None,
            ..AppState::default()
        });
        assert_eq!(enqueue(&unavailable, false)["state"], "failed");
        assert!(
            status(&unavailable)["error"]
                .as_str()
                .unwrap()
                .contains("已保存")
        );
        let state = Arc::new(AppState::default());
        state.shutting_down.store(true, Ordering::Release);
        enqueue(&state, true);
        assert_eq!(settled(&state).await["state"], "saved");
    }

    #[tokio::test]
    async fn queued_apply_waits_for_restart_without_holding_the_lifecycle_lock() {
        let state = Arc::new(AppState::default());
        state.restart_in_progress.store(true, Ordering::Release);
        let restart_guard = RestartInProgressGuard {
            state: state.clone(),
        };
        let pending = enqueue(&state, false);
        tokio::task::yield_now().await;
        let lifecycle =
            tokio::time::timeout(Duration::from_secs(1), state.runtime_operation.lock())
                .await
                .expect("scheduled restart must still be able to acquire the lifecycle lock");
        assert_eq!(status(&state), pending);
        drop(lifecycle);
        drop(restart_guard);
        assert_eq!(settled(&state).await["state"], "saved");
    }

    #[tokio::test]
    async fn successful_launch_confirms_only_the_same_config_without_pending_work() {
        let state = Arc::new(AppState::default());
        let config = state.config.read().await.clone();
        for terminal in [
            ConfigApplyStatus::Failed {
                revision: 7,
                error: "previous failure".into(),
            },
            ConfigApplyStatus::RestartRequired { revision: 7 },
            ConfigApplyStatus::Saved { revision: 7 },
        ] {
            {
                let mut queue = state.config_apply.lock().unwrap();
                queue.revision = 7;
                queue.status = terminal;
            }
            confirm_launch(&state, &config).await;
            assert_eq!(status(&state), json!({"revision":8,"state":"applied"}));
            confirm_launch(&state, &config).await;
            assert_eq!(status(&state), json!({"revision":8,"state":"applied"}));
        }
        let lifecycle = state.runtime_operation.lock().await;
        let pending = enqueue(&state, false);
        confirm_launch(&state, &config).await;
        assert_eq!(status(&state), pending);
        drop(lifecycle);
        settled(&state).await;
        state.config.write().await.user_scripts = vec!["// newer save".into()];
        let previous = status(&state);
        confirm_launch(&state, &config).await;
        assert_eq!(status(&state), previous);
    }
}
