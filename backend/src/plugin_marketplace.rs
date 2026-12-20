use std::path::Path;

use anyhow::{Context, Result};
use codey_runtime_core::plugin_marketplace::{self as runtime, CuratedMarketplaces};
use serde_json::{Value, json};

/// Repairs the official/local marketplace registration without touching the
/// Codex installation directory. The core crate owns the platform-specific
/// config format and embedded marketplace snapshot; Codey only exposes a small,
/// console-friendly status/repair API around it.
pub fn ensure_marketplaces(home: &Path) -> Result<Value> {
    let retired_legacy = retire_legacy_computer_use(home)?;
    let remote = runtime::ensure_openai_curated_remote_marketplace_available(home)
        .context("初始化 Codey 内置插件市场失败")?;
    let curated_changed = runtime::ensure_openai_curated_marketplace_config(home)
        .context("迁移插件市场兼容配置失败")?;
    let mut status = marketplaces_status(home)?;
    status["initializedRemote"] = remote.initialized.into();
    status["configuredRemote"] = remote.configured.into();
    status["configChanged"] = (retired_legacy || remote.configured || curated_changed).into();
    Ok(status)
}

pub fn retire_legacy_computer_use(home: &Path) -> Result<bool> {
    runtime::retire_managed_legacy_computer_use(home).context("清理已退役的旧桌面插件配置失败")
}

/// Reads marketplace availability and registration without creating files or
/// changing Codex configuration. Repairs are deliberately kept in
/// `ensure_marketplaces` so opening Codey settings remains side-effect free.
pub fn marketplaces_status(home: &Path) -> Result<Value> {
    let CuratedMarketplaces { official, remote } = runtime::curated_marketplaces_status(home)?;
    let needs_repair = remote.needs_repair() || !official.config_registered;
    Ok(json!({
        "officialMarketplace": official.marketplace_root.is_some(),
        "officialPath": official.marketplace_root,
        "remoteMarketplace": remote.marketplace_root.is_some(),
        "remoteRegistered": remote.config_registered,
        "remotePath": remote.marketplace_root,
        "managedConfigCompatible": official.config_registered,
        "needsRepair": needs_repair,
        "status": if needs_repair { "needs_repair" } else { "ready" },
        "localMarketplacePath": home.join(".tmp/plugins-remote").to_string_lossy(),
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn write_marketplace(home: &Path, directory: &str, name: &str, plugin: &str) {
        let root = home.join(".tmp").join(directory);
        fs::create_dir_all(root.join(".agents").join("plugins")).unwrap();
        let manifest_dir = root.join("plugins").join(plugin).join(".codex-plugin");
        fs::create_dir_all(&manifest_dir).unwrap();
        fs::write(
            manifest_dir.join("plugin.json"),
            json!({"name": plugin}).to_string(),
        )
        .unwrap();
        fs::write(
            root.join(".agents")
                .join("plugins")
                .join("marketplace.json"),
            serde_json::to_vec(&json!({
                "name": name,
                "plugins": [{"name": plugin, "path": format!("./plugins/{plugin}")}],
            }))
            .unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn marketplace_read_failures_are_not_repair_suggestions() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let config = home.join("config.toml");
        fs::write(&config, "private_key = [broken").unwrap();
        let error = marketplaces_status(home).unwrap_err().to_string();
        assert!(error.contains("config.toml"), "{error}");
        assert!(!error.contains("private_key"));
        assert!(!home.join(".tmp").exists());
        fs::remove_file(&config).unwrap();
        fs::create_dir(&config).unwrap();
        assert!(marketplaces_status(home).is_err());
        fs::remove_dir(&config).unwrap();
        let index = home.join(".tmp/plugins-remote/.agents/plugins/marketplace.json");
        fs::create_dir_all(&index).unwrap();
        assert!(
            marketplaces_status(home)
                .unwrap_err()
                .to_string()
                .contains("marketplace.json")
        );
        assert!(index.is_dir());
    }

    #[test]
    fn marketplace_status_is_read_only_when_repair_is_needed() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let config_path = home.join("config.toml");
        let original = b"model_provider = \"openai\"\n";
        fs::write(&config_path, original).unwrap();

        let status = marketplaces_status(home).unwrap();

        assert_eq!(status["needsRepair"], true);
        assert_eq!(status["status"], "needs_repair");
        assert_eq!(
            status["localMarketplacePath"],
            home.join(".tmp/plugins-remote").to_string_lossy().as_ref()
        );
        assert_eq!(status["officialMarketplace"], false);
        assert_eq!(status["remoteMarketplace"], false);
        assert!(status.get("computerUse").is_none());
        assert_eq!(fs::read(&config_path).unwrap(), original);
        assert!(!home.join(".tmp").exists());
    }

    #[test]
    fn marketplace_repair_installs_the_embedded_snapshot_and_retires_legacy_computer_use() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let legacy_root = home.join(".tmp/marketplaces/codey-local");
        fs::create_dir_all(&legacy_root).unwrap();
        fs::write(
            legacy_root.join(".codey-owner"),
            b"Codey managed computer-use plugin v1\n",
        )
        .unwrap();
        fs::write(
            home.join("config.toml"),
            format!(
                "[marketplaces.codey-local]\nsource_type = 'local'\nsource = '{}'\n\n[plugins.\"codey-computer-use@codey-local\"]\nenabled = true\n",
                legacy_root.display()
            ),
        )
        .unwrap();

        let before = marketplaces_status(home).unwrap();
        assert_eq!(before["managedConfigCompatible"], false);
        assert_eq!(before["needsRepair"], true);

        let repair = ensure_marketplaces(home).unwrap();
        let status = marketplaces_status(home).unwrap();

        assert_eq!(repair["initializedRemote"], true);
        assert_eq!(repair["configuredRemote"], true);
        assert_eq!(repair["configChanged"], true);
        assert_eq!(status["officialMarketplace"], false);
        assert_eq!(status["remoteMarketplace"], true);
        assert_eq!(status["remoteRegistered"], true);
        assert_eq!(status["managedConfigCompatible"], true);
        assert_eq!(status["needsRepair"], false);
        assert_eq!(status["status"], "ready");
        assert_eq!(repair["status"], status["status"]);
        assert_eq!(
            repair["localMarketplacePath"],
            home.join(".tmp/plugins-remote").to_string_lossy().as_ref()
        );
        assert!(!legacy_root.exists());
        assert!(
            !fs::read_to_string(home.join("config.toml"))
                .unwrap()
                .contains("codey-local")
        );
    }

    #[test]
    fn marketplace_repair_preserves_custom_codey_local_marketplace() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fs::write(
            home.join("config.toml"),
            "[marketplaces.codey-local]\nsource_type='local'\nsource='/custom'\n",
        )
        .unwrap();
        ensure_marketplaces(home).unwrap();
        assert!(!home.join(".tmp/marketplaces/codey-local").exists());
        let config = codey_runtime_core::config_manager::ConfigManager::for_home(home)
            .load()
            .unwrap();
        assert_eq!(
            config.document()["marketplaces"]["codey-local"]["source"].as_str(),
            Some("/custom")
        );
        assert_eq!(marketplaces_status(home).unwrap()["needsRepair"], false);
    }

    #[test]
    fn marketplace_repair_replaces_managed_reserved_entries() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let official_root = home.join(".tmp").join("plugins");
        let remote_root = home.join(".tmp").join("plugins-remote");
        fs::write(
            home.join("config.toml"),
            format!(
                r#"model = "gpt-5"

[marketplaces.openai-curated]
source_type = "local"
source = {}

[marketplaces.openai-api-curated]
source_type = "local"
source = {}

[marketplaces.openai-curated-remote]
source_type = "local"
source = {}
"#,
                toml_edit::value(format!(r"\\?\{}", official_root.display())),
                toml_edit::value(format!(r"\\?\{}", official_root.display())),
                toml_edit::value(format!(r"\\?\{}", remote_root.display())),
            ),
        )
        .unwrap();

        let repair = ensure_marketplaces(home).unwrap();
        let status = marketplaces_status(home).unwrap();
        let config = fs::read_to_string(home.join("config.toml")).unwrap();
        let parsed = config.parse::<toml_edit::DocumentMut>().unwrap();
        let marketplaces = parsed["marketplaces"].as_table().unwrap();

        assert_eq!(repair["initializedRemote"], true);
        assert!(marketplaces.get("openai-curated").is_none());
        assert!(marketplaces.get("openai-api-curated").is_none());
        assert!(marketplaces.get("openai-curated-remote").is_none());
        assert_eq!(
            marketplaces["codey-curated"]["source"].as_str(),
            Some(
                if cfg!(windows) {
                    format!(r"\\?\{}", remote_root.display())
                } else {
                    remote_root.to_string_lossy().into_owned()
                }
                .as_str()
            )
        );
        assert_eq!(parsed["model"].as_str(), Some("gpt-5"));
        assert_eq!(status["needsRepair"], false);
    }

    #[test]
    fn marketplace_status_repairs_cached_remote_registration() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        write_marketplace(
            home,
            "plugins-remote",
            "openai-curated-remote",
            "product-design",
        );

        let before = marketplaces_status(home).unwrap();
        let repair = ensure_marketplaces(home).unwrap();
        let after = marketplaces_status(home).unwrap();

        assert_eq!(before["remoteMarketplace"], true);
        assert_eq!(before["remoteRegistered"], false);
        assert_eq!(before["needsRepair"], true);
        assert_eq!(repair["configuredRemote"], true);
        assert_eq!(after["remoteRegistered"], true);
        assert_eq!(after["managedConfigCompatible"], true);
        assert_eq!(after["needsRepair"], false);
    }
}
