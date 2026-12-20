use serde_json::{Value, json};

use crate::{codex_config::codex_home, error_log, plugin_marketplace};

pub(super) async fn invoke(command: &str) -> Result<Value, String> {
    let home = codex_home();
    let repair = command == "repair_plugin_marketplace";
    let result = tokio::task::spawn_blocking(move || {
        if repair {
            plugin_marketplace::ensure_marketplaces(home)
        } else {
            plugin_marketplace::marketplaces_status(home)
        }
    })
    .await
    .map_err(|error| format!("插件市场任务 {command} 异常退出：{error}"))
    .and_then(|result| result.map_err(|error| error.to_string()));
    if let Err(error) = &result {
        let (code, operation) = if repair {
            ("patch_failed", "repair_plugin_marketplace")
        } else {
            ("patch_status_failed", "read_plugin_marketplace_status")
        };
        error_log::record_failure(code, operation, error.clone(), json!({"codexHome": home}));
    }
    result
}
