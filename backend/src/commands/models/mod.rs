//! 模型命令在入口解析请求，保存逻辑只处理已验证类型的参数。

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};

use super::{
    AppState, STARTUP_PROVIDER_MODEL_SYNC_TIMEOUT, SubagentHotReloadOutcome, argument,
    ensure_local_route_config_writable, hot_reload_runtime_subagent_config, optional_argument,
    redacted_config, runtime_config_requires_restart, save_config_to_store, string_argument,
};
use crate::cdp;
use crate::codex_config::codex_home;
use crate::codex_provider;
use crate::config::{CodeyConfig, ProviderProfile, validate_provider_profiles};
use crate::error_log;
use crate::local_router;
use crate::model_catalog;
use crate::model_id;
use crate::provider_models;
use crate::subagent_policy;

// Record only stage names and durations, never route credentials or model payloads.
pub(crate) struct ModelOperationTimings {
    started: std::time::Instant,
    previous: std::time::Instant,
    detail: serde_json::Map<String, Value>,
}

impl ModelOperationTimings {
    pub(crate) fn new(operation: &'static str) -> Self {
        let started = std::time::Instant::now();
        Self {
            started,
            previous: started,
            detail: serde_json::Map::from_iter([("operation".into(), json!(operation))]),
        }
    }

    pub(crate) fn mark(&mut self, stage: &'static str) {
        let now = std::time::Instant::now();
        self.detail.insert(
            stage.into(),
            json!(now.duration_since(self.previous).as_millis() as u64),
        );
        self.previous = now;
    }
}

impl Drop for ModelOperationTimings {
    fn drop(&mut self) {
        self.detail.insert(
            "totalMs".into(),
            json!(self.started.elapsed().as_millis() as u64),
        );
        let _ = codey_runtime_core::diagnostic_log::append_diagnostic_log(
            "models.operation_timings",
            Value::Object(std::mem::take(&mut self.detail)),
        );
    }
}

mod catalog_refresh;
mod defaults;
mod delivery;
mod native;
mod routes;
mod selection;
mod state;
mod sync;
#[cfg(test)]
mod tests;

pub(crate) use catalog_refresh::*;
pub use defaults::*;
pub(crate) use delivery::*;
pub(crate) use native::*;
pub use routes::*;
pub(crate) use selection::*;
pub(crate) use state::*;
pub use sync::*;

pub(super) async fn invoke(
    state: &Arc<AppState>,
    command: &str,
    args: &Value,
) -> Result<Value, String> {
    match command {
        "sync_current_provider" => sync_current_provider_command(state).await,
        "set_route_enabled" => {
            set_route_enabled(
                state,
                string_argument(args, "routeId")?,
                argument(args, "enabled")?,
                argument(args, "expectedRevision")?,
            )
            .await
        }
        "reorder_route_models" => {
            reorder_route_models(
                state,
                string_argument(args, "routeId")?,
                argument(args, "models")?,
                argument(args, "expectedRevision")?,
            )
            .await
        }
        "delete_route" => {
            delete_route(
                state,
                string_argument(args, "routeId")?,
                argument(args, "expectedRevision")?,
            )
            .await
        }
        "fetch_route_models" => {
            fetch_route_models(
                state,
                string_argument(args, "routeId")?,
                argument(args, "expectedRevision")?,
            )
            .await
        }
        "save_selected_models" => {
            save_selected_models(
                state,
                ModelSelectionInput {
                    official_models: argument(args, "officialModels")?,
                    third_party_models: argument(args, "thirdPartyModels")?,
                    manual_third_party_models: optional_argument(args, "manualThirdPartyModels")?
                        .unwrap_or_default(),
                    deleted_third_party_models: optional_argument(args, "deletedThirdPartyModels")?
                        .unwrap_or_default(),
                    supports_auto_review: optional_argument(args, "supportsAutoReview")?,
                    route_id: optional_argument(args, "routeId")?.flatten(),
                    reasoning_efforts: optional_argument(args, "reasoningEfforts")?,
                    model_contexts: optional_argument(args, "modelContexts")?,
                    model_ultrafast: optional_argument(args, "modelUltrafast")?,
                },
            )
            .await
        }
        "save_default_model" => {
            save_default_model(
                state,
                string_argument(args, "model")?,
                optional_argument(args, "routeId")?.flatten(),
            )
            .await
        }
        "save_official_route_models" => {
            let route_id = string_argument(args, "routeId")?;
            let models = argument(args, "models")?;
            if let Some(efforts) = args.get("reasoningEfforts")
                && !efforts.as_object().is_some_and(serde_json::Map::is_empty)
            {
                return Err(
                    "官方线路的思考强度由官方模型目录决定，请移除 reasoningEfforts 参数".into(),
                );
            }
            save_official_route_models(
                state,
                OfficialRouteModelSave {
                    route_id,
                    models,
                    enabled: optional_argument(args, "enabled")?,
                    show_account_usage: optional_argument(args, "showAccountUsageInHeader")?,
                    model_contexts: optional_argument(args, "modelContexts")?,
                    upstream_proxy: optional_argument(args, "upstreamProxy")?,
                    account_id: optional_argument(args, "accountId")?,
                    route_name: optional_argument(args, "routeName")?,
                    route_short_name: optional_argument(args, "routeShortName")?,
                    base_url: optional_argument(args, "baseUrl")?,
                    max_concurrency: optional_argument(args, "maxConcurrency")?,
                },
            )
            .await
        }
        _ => Err(format!("未知 Codey API 命令：{command}")),
    }
}
