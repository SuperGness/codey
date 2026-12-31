use super::*;

impl CodeyRuntime {
    pub(crate) fn with_context_budgets_for_test(
        mut self,
        home: &std::path::Path,
        catalog: Option<&std::path::Path>,
    ) -> Self {
        self.context_budgets = model_catalog::RuntimeContextBudgets::from_catalog(
            home,
            &self.applied_config,
            catalog,
            Default::default(),
        )
        .unwrap();
        self
    }

    pub(crate) fn with_global_context_budget_for_test(
        mut self,
        global: crate::codex_config::GlobalContextBudget,
        lease_active: bool,
    ) -> Self {
        self.global_context_budget = global;
        self.context_budget_lease_active = lease_active;
        self
    }

    pub(crate) fn with_runtime_catalog_sync_for_test(
        mut self,
        home: PathBuf,
        pointer_file: PathBuf,
        active_json_path: PathBuf,
    ) -> Self {
        self.runtime_catalog_sync_enabled = true;
        self.runtime_catalog_test_paths = Some((home, pointer_file, active_json_path));
        self
    }

    pub(crate) async fn replace_model_delivery_target_for_test(&self, websocket_url: &str) {
        *self.injection_websocket_url.write().await = Arc::from(websocket_url);
    }

    pub(crate) fn for_model_delivery_test(
        config: CodeyConfig,
        websocket_url: &str,
        local_router: Option<LocalRouter>,
    ) -> Self {
        Self {
            codex_app_path: PathBuf::new(),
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
            applied_subagent_config: RwLock::new(Arc::new(RuntimeSubagentConfig::from_config(
                &config,
            ))),
            olem_active: config.olem_enabled,
            olem_startup_error: None,
            applied_config: config,
            subagent_restart_config: RwLock::new(None),
            subagent_route_catalog_installed: true,
            injection_statuses: Arc::new(RwLock::new(Arc::from([]))),
            injection_scripts: cdp::prepare_injection_scripts(false, false, false, &[]),
            injection_websocket_url: Arc::new(RwLock::new(Arc::from(websocket_url))),
            child: Arc::new(Mutex::new(None)),
            process_id: None,
            #[cfg(windows)]
            tracked_process_id: None,
            #[cfg(unix)]
            unix_processes: UnixCodexProcesses::default(),
            watchdog_shutdown: Mutex::new(None),
            watchdog_task: Mutex::new(None),
            exit_watchdog_shutdown: Mutex::new(None),
            exit_watchdog_task: Mutex::new(None),
            session_official_account_id: Mutex::new(None),
            local_router,
        }
    }
}
