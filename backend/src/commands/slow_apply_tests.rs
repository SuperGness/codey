use super::*;

const TEST_WATCHDOG: Duration = Duration::from_secs(15);

type Reconcile = dyn Fn(&CodeyConfig) -> anyhow::Result<crate::codex_config::RuntimeSubagentReconcileReport>
    + Send
    + Sync;

#[tokio::test]
async fn subagent_restart_requires_a_confirmed_registration_change() {
    for registration_changed in [false, true] {
        let initial = CodeyConfig {
            subagent_optimization: true,
            local_router_enabled: false,
            ..Default::default()
        };
        let mut latest = initial.clone();
        latest.subagent_reasoning_effort = "high".into();
        let runtime = Arc::new(CodeyRuntime::for_model_delivery_test(
            initial.clone(),
            "ws://unused",
            None,
        ));
        let state = Arc::new(AppState {
            config: RwLock::new(latest.clone()),
            runtime: Mutex::new(Some(runtime.clone())),
            slow_apply_test: TestHooks {
                subagents: Some(Arc::new(move |_| {
                    if registration_changed {
                        Err(crate::codex_config::SubagentRoleRegistrationChanged.into())
                    } else {
                        anyhow::bail!("test role file write failed")
                    }
                })),
                ..Default::default()
            },
            ..Default::default()
        });
        assert!(!runtime_config_requires_restart(&state, &latest).await);
        let outcome = hot_reload_runtime_subagent_config(&state, &latest).await;
        assert_eq!(outcome.requires_restart(), registration_changed);
        assert_eq!(
            outcome.health(),
            if registration_changed {
                "pending_restart"
            } else {
                "failed"
            }
        );
        assert_eq!(
            runtime_config_requires_restart(&state, &latest).await,
            registration_changed
        );
        assert_eq!(
            runtime_status(&state).await.unwrap()["restartRequired"],
            registration_changed
        );
        *state.config.write().await = initial.clone();
        assert!(!runtime_config_requires_restart(&state, &initial).await);
        runtime.mark_subagent_config_applied(&latest).await;
        assert!(!runtime_config_requires_restart(&state, &latest).await);
    }
}

#[derive(Default)]
pub(super) struct TestHooks {
    pub request_log: Option<Arc<Gate>>,
    pub subagents: Option<Arc<Reconcile>>,
}

#[derive(Default)]
pub(super) struct Gate {
    entered: Notify,
    release: Notify,
}

impl Gate {
    pub async fn wait(&self) {
        self.entered.notify_one();
        self.release.notified().await;
    }
}

async fn settled(state: &AppState) -> Value {
    tokio::time::timeout(TEST_WATCHDOG, async {
        loop {
            let result = config_apply::status(state);
            if result["state"] != "pending" {
                return result;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

async fn save_without_waiting(state: &Arc<AppState>, config: CodeyConfig) -> Value {
    let result = tokio::time::timeout(TEST_WATCHDOG, save_codey_config(state, config))
        .await
        .expect("slow application must not block a subsequent save")
        .unwrap();
    assert_eq!(state.store.load().unwrap(), *state.config.read().await);
    result
}

#[tokio::test]
async fn request_log_wait_releases_config_lock_and_rejects_old_result() {
    let directory = tempfile::tempdir().unwrap();
    let config = CodeyConfig {
        local_router_enabled: true,
        ..Default::default()
    };
    let gate = Arc::new(Gate::default());
    let state = Arc::new(AppState {
        store: ConfigStore::new(directory.path().join("config.json")),
        config: RwLock::new(config.clone()),
        runtime: Mutex::new(Some(Arc::new(CodeyRuntime::for_model_delivery_test(
            config.clone(),
            "ws://unused",
            None,
        )))),
        slow_apply_test: TestHooks {
            request_log: Some(gate.clone()),
            ..Default::default()
        },
        ..Default::default()
    });
    let lifecycle = state.runtime_operation.lock().await;
    let delivery = tokio::spawn({
        let state = state.clone();
        async move { hot_reload_runtime_request_log_locked(&state, &config).await }
    });
    gate.entered.notified().await;
    let mut newer = state.config.read().await.clone();
    newer.route_request_log.enabled = !newer.route_request_log.enabled;
    let saved = save_without_waiting(&state, newer).await;
    assert_eq!(saved["configApply"]["state"], "pending");
    gate.release.notify_one();
    assert_eq!(delivery.await.unwrap().health(), "superseded");
    // No renderer is needed for this test; release the real queued delivery.
    *state.runtime.lock().await = None;
    drop(lifecycle);
    assert_eq!(
        settled(&state).await["revision"],
        saved["configApply"]["revision"]
    );
}

#[tokio::test]
async fn role_worker_wait_releases_config_lock_and_does_not_mark_old_roles_applied() {
    let directory = tempfile::tempdir().unwrap();
    let config = CodeyConfig {
        subagent_optimization: true,
        local_router_enabled: false,
        ..Default::default()
    };
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let entered_tx = BlockingMutex::new(Some(entered_tx));
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let release_rx = BlockingMutex::new(release_rx);
    let runtime = Arc::new(CodeyRuntime::for_model_delivery_test(
        config.clone(),
        "ws://unused",
        None,
    ));
    let state = Arc::new(AppState {
        store: ConfigStore::new(directory.path().join("config.json")),
        config: RwLock::new(config.clone()),
        runtime: Mutex::new(Some(runtime.clone())),
        slow_apply_test: TestHooks {
            subagents: Some(Arc::new(move |_| {
                if let Some(entered) = entered_tx.lock().unwrap().take() {
                    entered.send(()).unwrap();
                    release_rx.lock().unwrap().recv().unwrap();
                }
                Ok(Default::default())
            })),
            ..Default::default()
        },
        ..Default::default()
    });
    let delivery = tokio::spawn({
        let state = state.clone();
        async move { hot_reload_runtime_subagent_config(&state, &config).await }
    });
    entered_rx.await.unwrap();
    let mut newer = state.config.read().await.clone();
    let role = newer.subagent_roles.get_mut("codey_explorer").unwrap();
    role.reasoning_effort = if role.reasoning_effort == "high" {
        "low"
    } else {
        "high"
    }
    .into();
    save_without_waiting(&state, newer).await;
    release_tx.send(()).unwrap();
    assert_eq!(delivery.await.unwrap().health(), "superseded");
    let result = settled(&state).await;
    assert_ne!(result["state"], "failed", "{result}");
    assert_eq!(
        runtime.applied_subagent_config().await.as_ref(),
        &RuntimeSubagentConfig::from_config(&*state.config.read().await)
    );
}
