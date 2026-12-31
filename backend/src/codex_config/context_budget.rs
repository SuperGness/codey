use super::*;
use serde_json::Value as JsonValue;

const KEYS: [&str; 2] = ["model_context_window", "model_auto_compact_token_limit"];

/// 只记录被暂时移除的预算字段，不保存 Provider 或凭据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ContextBudgetLease {
    removed: String,
}

fn remove_fields(document: &mut DocumentMut) -> DocumentMut {
    let mut removed = DocumentMut::new();
    for key in KEYS {
        if let Some(item) = document.as_table_mut().remove(key) {
            removed[key] = item;
        }
    }
    let mut removed_profiles = Table::new();
    removed_profiles.set_implicit(true);
    if let Some(profiles) = document
        .get_mut("profiles")
        .and_then(Item::as_table_like_mut)
    {
        for (name, item) in profiles.iter_mut() {
            let Some(profile) = item.as_table_like_mut() else {
                continue;
            };
            // 行尾注释随值保存，只能写进标准表；内联表带注释会变成无法解析的 TOML。
            let mut fields = Table::new();
            for key in KEYS {
                if let Some(field) = profile.remove(key) {
                    fields.insert(key, field);
                }
            }
            if fields.is_empty() {
                continue;
            }
            // 点号写法的 profile 移空后不会再输出，改为显式空表，恢复时才不会误认为已被用户删除。
            if profile.is_empty() {
                profile.set_dotted(false);
                if let Some(table) = item.as_table_mut() {
                    table.set_implicit(false);
                }
            }
            removed_profiles.insert(name.get(), Item::Table(fields));
        }
    }
    if !removed_profiles.is_empty() {
        removed.insert("profiles", Item::Table(removed_profiles));
    }
    removed
}

fn effective_budget(document: &DocumentMut, key: &str) -> Option<i64> {
    document
        .get("profile")
        .and_then(Item::as_str)
        .and_then(|name| document.get("profiles")?.get(name)?.get(key))
        .or_else(|| document.get(key))
        .and_then(Item::as_integer)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GlobalContextBudget {
    window: Option<i64>,
    threshold: Option<i64>,
}

impl GlobalContextBudget {
    pub(crate) fn is_configured(self) -> bool {
        self.window.is_some() || self.threshold.is_some()
    }

    pub(crate) fn from_document(document: &DocumentMut) -> Self {
        Self {
            window: effective_budget(document, KEYS[0]),
            threshold: effective_budget(document, KEYS[1]),
        }
    }

    pub(crate) fn apply(self, model: &mut serde_json::Map<String, JsonValue>) {
        let mut effective_window = model.get("context_window").and_then(JsonValue::as_i64);
        let previous_window = effective_window;
        let maximum = model.get("max_context_window").and_then(JsonValue::as_i64);
        if let Some(window) = self.window {
            let clamped = maximum.map_or(window, |max| window.min(max));
            model.insert("context_window".into(), clamped.into());
            effective_window = Some(clamped);
        }
        if let Some(threshold) = self.threshold {
            // 当 context_window 被模型最大容量钳制时，必须同步按比例/上限钳制自动压缩阈值，
            // 避免出现 auto_compact_token_limit >= context_window 导致自动压缩永远不触发。
            let effective_threshold = match (self.window, effective_window) {
                (Some(configured), Some(clamped)) if configured > 0 && clamped < configured => {
                    ((i128::from(threshold) * i128::from(clamped)) / i128::from(configured))
                        .clamp(1, i128::from(clamped.saturating_sub(1).max(1)))
                        as i64
                }
                (_, Some(window)) if window > 1 && threshold >= window => window.saturating_sub(1),
                _ => threshold,
            };
            model.insert(
                "auto_compact_token_limit".into(),
                effective_threshold.into(),
            );
        } else if let (Some(clamped), Some(existing_limit)) = (
            effective_window,
            model
                .get("auto_compact_token_limit")
                .and_then(JsonValue::as_i64),
        ) {
            if let Some(prev) = previous_window
                && prev > 0
                && clamped > 0
                && clamped < prev
            {
                let scaled = ((i128::from(existing_limit) * i128::from(clamped)) / i128::from(prev))
                    .clamp(1, i128::from(clamped.saturating_sub(1).max(1)))
                    as i64;
                model.insert("auto_compact_token_limit".into(), scaled.into());
            } else if clamped > 1 && existing_limit >= clamped {
                model.insert(
                    "auto_compact_token_limit".into(),
                    clamped.saturating_sub(1).into(),
                );
            }
        }
    }
}

pub(super) fn prepare(
    home: &Path,
    persistent: &DocumentMut,
    effective: &mut DocumentMut,
    contexts: Option<&BTreeMap<String, crate::config::ModelContextConfig>>,
) -> Result<Option<ContextBudgetLease>> {
    let Some(contexts) = contexts.filter(|contexts| !contexts.is_empty()) else {
        return Ok(None);
    };
    let mut cleaned = persistent.clone();
    let removed = remove_fields(&mut cleaned);
    if removed.is_empty() {
        return Ok(None);
    }
    let source = resolved_model_catalog_path(effective, home)
        .context("自定义上下文预算缺少运行时模型目录")?;
    let mut catalog: JsonValue = serde_json::from_slice(&fs::read(&source)?)?;
    let models = catalog
        .get_mut("models")
        .and_then(JsonValue::as_array_mut)
        .context("上下文预算目录缺少 models 数组")?;
    let global = GlobalContextBudget::from_document(persistent);
    let uses_shared = source == home.join(crate::model_catalog::relative_path());
    for model in models {
        let slug = model
            .get("slug")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        if contexts.keys().any(|key| crate::model_id::equal(key, slug)) {
            continue;
        }
        // 全局设置覆盖目录值，私有副本仍跟随原目录中的模型声明。
        let fields = model
            .as_object_mut()
            .context("上下文预算目录中的模型条目必须是对象")?;
        global.apply(fields);
        if uses_shared {
            fields.insert("codey_context_from_runtime_catalog".into(), true.into());
        }
    }
    let bytes = serde_json::to_vec_pretty(&catalog)?;
    let path = home
        .join("model-catalogs/context-overrides")
        .join(format!("{}.json", crate::fs_util::sha256_hex(&bytes)));
    atomic_write(&path, &bytes)?;
    effective["model_catalog_json"] = value(path.to_string_lossy().into_owned());
    remove_fields(effective);
    Ok(Some(ContextBudgetLease {
        removed: removed.to_string(),
    }))
}

impl ContextBudgetLease {
    fn marker(&self) -> String {
        format!(
            "# Codey context budget lease: {}\n",
            crate::fs_util::sha256_hex(self.removed.as_bytes())
        )
    }

    pub(super) fn apply(&self, home: &Path, original: &[u8]) -> Result<()> {
        let manager = ConfigManager::new(home.join("config.toml"));
        let snapshot = manager.load()?;
        anyhow::ensure!(
            snapshot.raw() == original,
            "Codex 配置已变化，取消应用上下文预算，请重试"
        );
        let mut document = snapshot.document().clone();
        remove_fields(&mut document);
        let trailing = document.trailing().as_str().unwrap_or_default().to_string();
        let rendered = document.to_string();
        let separator = if rendered.is_empty() || rendered.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        document.set_trailing(format!("{trailing}{separator}{}", self.marker()));
        manager.replace_document(
            Some(snapshot.revision()),
            document,
            "temporarily use per-model context budgets",
            "codex_config.context_budget.apply",
        )?;
        Ok(())
    }

    pub(super) fn restore(&self, home: &Path) -> Result<()> {
        let manager = ConfigManager::new(home.join("config.toml"));
        let snapshot = manager.load()?;
        if !snapshot.exists() {
            return Ok(());
        }
        let raw = std::str::from_utf8(snapshot.raw())?;
        let marker = self.marker();
        // 租约先落盘、配置后提交；若尚未提交就崩溃，不恢复未曾移除的字段。
        if !raw.lines().any(|line| line == marker.trim_end()) {
            return Ok(());
        }
        let saved = parse_document(&self.removed)?;
        let cleaned = raw
            .split_inclusive('\n')
            .filter(|line| line.trim_end_matches(['\r', '\n']) != marker.trim_end())
            .collect::<String>();
        let mut document = parse_document(&cleaned)?;
        for key in KEYS {
            if !document.contains_key(key)
                && let Some(item) = saved.get(key)
            {
                document[key] = item.clone();
            }
        }
        if let Some(profiles) = saved.get("profiles").and_then(Item::as_table_like) {
            for (name, profile) in profiles.iter() {
                // 用户删除了 profile 时不重新创建它。
                if let Some(current) = document
                    .get_mut("profiles")
                    .and_then(|profiles| profiles.get_mut(name))
                {
                    let inline = current.is_inline_table();
                    let Some(current) = current.as_table_like_mut() else {
                        continue;
                    };
                    for key in KEYS {
                        if !current.contains_key(key)
                            && let Some(item) = profile.get(key)
                        {
                            let mut item = item.clone();
                            // 内联表不能保留行尾注释，否则会注释掉后面的内容。
                            if inline && let Some(value) = item.as_value_mut() {
                                value.decor_mut().clear();
                            }
                            current.insert(key, item);
                        }
                    }
                }
            }
        }
        if document.to_string().as_bytes() != snapshot.raw() {
            manager.replace_document(
                Some(snapshot.revision()),
                document,
                "restore global context settings without replacing user edits",
                "codex_config.context_budget.restore",
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(
        home: &Path,
        config: &str,
    ) -> (
        DocumentMut,
        BTreeMap<String, crate::config::ModelContextConfig>,
    ) {
        fs::write(home.join("config.toml"), config).unwrap();
        fs::write(home.join("catalog.json"), serde_json::to_vec(&json!({"models":[
            {"slug":"custom", "context_window":1000000, "max_context_window":1000000, "auto_compact_token_limit":800000},
            {"slug":"other", "context_window":272000, "max_context_window":872000, "auto_compact_token_limit":240000}
        ]})).unwrap()).unwrap();
        let policies = BTreeMap::from([(
            "custom".into(),
            crate::config::ModelContextConfig {
                context_window_tokens: 1000000,
                auto_compact_token_limit: Some(800000),
                reserve_output_tokens: None,
            },
        )]);
        (parse_document(config).unwrap(), policies)
    }

    #[test]
    fn context_budget_preserves_other_models_and_restores_global_config() {
        let temp = tempfile::tempdir().unwrap();
        let config = "model_catalog_json='catalog.json'\nmodel_context_window=372000\nmodel_auto_compact_token_limit=300000\n";
        let (persistent, policies) = fixture(temp.path(), config);
        let mut effective = persistent.clone();
        let lease = prepare(temp.path(), &persistent, &mut effective, Some(&policies))
            .unwrap()
            .unwrap();
        let catalog: JsonValue = serde_json::from_slice(
            &fs::read(effective["model_catalog_json"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(catalog["models"][0]["context_window"], 1000000);
        assert_eq!(catalog["models"][0]["auto_compact_token_limit"], 800000);
        assert_eq!(catalog["models"][1]["context_window"], 372000);
        assert_eq!(catalog["models"][1]["auto_compact_token_limit"], 300000);
        assert_eq!(
            fs::read_to_string(temp.path().join("config.toml")).unwrap(),
            config
        );
        lease.apply(temp.path(), config.as_bytes()).unwrap();
        let applied = read_codex_config_document(&temp.path().join("config.toml")).unwrap();
        assert!(!applied.contains_key(KEYS[0]));
        assert!(!applied.contains_key(KEYS[1]));
        lease.restore(temp.path()).unwrap();
        let restored = read_codex_config_document(&temp.path().join("config.toml")).unwrap();
        assert_eq!(restored[KEYS[0]].as_integer(), Some(372000));
        assert_eq!(restored[KEYS[1]].as_integer(), Some(300000));
        lease.restore(temp.path()).unwrap();
        assert!(
            prepare(
                temp.path(),
                &restored,
                &mut restored.clone(),
                Some(&BTreeMap::new())
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn context_budget_recovery_preserves_concurrent_edits_and_deleted_profiles() {
        let temp = tempfile::tempdir().unwrap();
        let config = "model_catalog_json='catalog.json'\nmodel_context_window=372000\nmodel_auto_compact_token_limit=300000\nprofile='work'\n[profiles.work]\nmodel_context_window=420000\n";
        let (persistent, policies) = fixture(temp.path(), config);
        let mut effective = persistent.clone();
        let lease = prepare(temp.path(), &persistent, &mut effective, Some(&policies))
            .unwrap()
            .unwrap();
        let catalog: JsonValue = serde_json::from_slice(
            &fs::read(effective["model_catalog_json"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(catalog["models"][1]["context_window"], 420000);
        lease.apply(temp.path(), config.as_bytes()).unwrap();
        let path = temp.path().join("config.toml");
        let mut concurrent = read_codex_config_document(&path).unwrap();
        concurrent[KEYS[0]] = value(500000);
        concurrent["model"] = value("user-selected");
        concurrent.as_table_mut().remove("profiles");
        fs::write(&path, concurrent.to_string()).unwrap();
        lease.restore(temp.path()).unwrap();
        let restored = read_codex_config_document(&path).unwrap();
        assert_eq!(restored[KEYS[0]].as_integer(), Some(500000));
        assert_eq!(restored[KEYS[1]].as_integer(), Some(300000));
        assert_eq!(restored["model"].as_str(), Some("user-selected"));
        assert!(!restored.contains_key("profiles"));
    }

    #[test]
    fn context_budget_restores_commented_and_dotted_fields() {
        let fields = |document: &DocumentMut| {
            let profile = |name: &str, key: &str| {
                let item = document.get("profiles")?.get(name)?.get(key)?;
                Some(item.as_value()?.clone().decorated("", "").to_string())
            };
            (
                document.get(KEYS[0]).and_then(Item::as_integer),
                profile("work", KEYS[0]),
                profile("work", "model"),
                profile("other", "model"),
            )
        };
        for (config, comment) in [
            (
                "model_context_window = 372000 # 根级\n[profiles.work]\nmodel_context_window = 420000 # 大仓库\n",
                Some("# 大仓库"),
            ),
            (
                "profiles.work.model_context_window = 420000 # 大仓库\n",
                Some("# 大仓库"),
            ),
            (
                "profiles.other.model = 'x'\nprofiles.work.model_context_window = 420000\n",
                None,
            ),
            (
                "profiles.work.model = 'x'\nprofiles.work.model_context_window = 420000\n",
                None,
            ),
            (
                "[profiles]\nwork.model_context_window = 420000\n[profiles.other]\nmodel = 'x'\n",
                None,
            ),
            (
                "[profiles]\nwork = { model_context_window = 420000 }\n",
                None,
            ),
            ("profiles = { work.model_context_window = 420000 }\n", None),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let config = format!("model_catalog_json = 'catalog.json'\nprofile = 'work'\n{config}");
            let (persistent, policies) = fixture(temp.path(), &config);
            let lease = prepare(
                temp.path(),
                &persistent,
                &mut persistent.clone(),
                Some(&policies),
            )
            .unwrap()
            .unwrap();
            lease.apply(temp.path(), config.as_bytes()).unwrap();
            let path = temp.path().join("config.toml");
            let applied = read_codex_config_document(&path).unwrap();
            assert!(applied["profiles"]["work"].is_table_like(), "{config}");
            assert!(applied["profiles"]["work"].get(KEYS[0]).is_none());

            lease.restore(temp.path()).unwrap();
            let raw = fs::read_to_string(&path).unwrap();
            let restored = parse_document(&raw).unwrap();
            assert_eq!(fields(&restored), fields(&persistent), "{raw}");
            assert!(comment.is_none_or(|comment| raw.contains(comment)), "{raw}");
            assert!(!raw.contains("Codey context budget lease"));
        }
    }

    #[test]
    fn context_budget_restores_commented_fields_into_a_profile_rewritten_inline() {
        let temp = tempfile::tempdir().unwrap();
        let config = "model_catalog_json = 'catalog.json'\nprofile = 'work'\n[profiles.work]\nmodel_context_window = 420000 # 大仓库\nmodel = 'x'\n";
        let (persistent, policies) = fixture(temp.path(), config);
        let lease = prepare(
            temp.path(),
            &persistent,
            &mut persistent.clone(),
            Some(&policies),
        )
        .unwrap()
        .unwrap();
        lease.apply(temp.path(), config.as_bytes()).unwrap();
        // 用户在使用期间把 profile 改写为内联表。
        let path = temp.path().join("config.toml");
        let edited = format!(
            "model_catalog_json = 'catalog.json'\nprofile = 'work'\nprofiles = {{ work = {{ model = 'y' }} }}\n{}",
            lease.marker()
        );
        fs::write(&path, edited).unwrap();

        lease.restore(temp.path()).unwrap();
        let restored = read_codex_config_document(&path).unwrap();
        let work = &restored["profiles"]["work"];
        assert_eq!(work[KEYS[0]].as_integer(), Some(420000));
        assert_eq!(work["model"].as_str(), Some("y"));
    }

    #[test]
    fn context_budget_failed_apply_does_not_restore_uncommitted_fields() {
        let temp = tempfile::tempdir().unwrap();
        let config = "model_catalog_json='catalog.json'\nmodel_context_window=372000\n";
        let (persistent, policies) = fixture(temp.path(), config);
        let lease = prepare(
            temp.path(),
            &persistent,
            &mut persistent.clone(),
            Some(&policies),
        )
        .unwrap()
        .unwrap();
        let concurrent = "model_catalog_json='catalog.json'\nmodel='changed'\n";
        fs::write(temp.path().join("config.toml"), concurrent).unwrap();
        assert!(lease.apply(temp.path(), config.as_bytes()).is_err());
        lease.restore(temp.path()).unwrap();
        assert_eq!(
            fs::read_to_string(temp.path().join("config.toml")).unwrap(),
            concurrent
        );
    }

    #[test]
    fn clamped_context_window_scales_auto_compact_threshold() {
        let mut model = serde_json::Map::new();
        model.insert("context_window".into(), 200_000.into());
        model.insert("max_context_window".into(), 200_000.into());

        GlobalContextBudget {
            window: Some(1_000_000),
            threshold: Some(800_000),
        }
        .apply(&mut model);

        assert_eq!(model["context_window"], 200_000);
        // 80% of 1M scaled proportionally to 200k => 160k (< 200k), never 800k.
        assert_eq!(model["auto_compact_token_limit"], 160_000);

        let mut threshold_only = serde_json::Map::new();
        threshold_only.insert("context_window".into(), 128_000.into());
        GlobalContextBudget {
            window: None,
            threshold: Some(300_000),
        }
        .apply(&mut threshold_only);
        assert_eq!(threshold_only["auto_compact_token_limit"], 127_999);

        // 仅配置 model_context_window（未配置 model_auto_compact_token_limit）时，
        // 既有 auto_compact_token_limit 也必须按比例缩放并保持小于新窗口。
        let mut window_only = serde_json::Map::new();
        window_only.insert("context_window".into(), 400_000.into());
        window_only.insert("max_context_window".into(), 400_000.into());
        window_only.insert("auto_compact_token_limit".into(), 360_000.into());
        GlobalContextBudget {
            window: Some(128_000),
            threshold: None,
        }
        .apply(&mut window_only);
        assert_eq!(window_only["context_window"], 128_000);
        assert_eq!(window_only["auto_compact_token_limit"], 115_200);

        // 无旧 context_window 但已有阈值 >= 新窗口时，直接钳制到 window - 1。
        let mut no_prev_window = serde_json::Map::new();
        no_prev_window.insert("auto_compact_token_limit".into(), 200_000.into());
        GlobalContextBudget {
            window: Some(128_000),
            threshold: None,
        }
        .apply(&mut no_prev_window);
        assert_eq!(no_prev_window["context_window"], 128_000);
        assert_eq!(no_prev_window["auto_compact_token_limit"], 127_999);
    }
}
