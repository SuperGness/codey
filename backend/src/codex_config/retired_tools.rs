//! 旧版曾把服务和使用指引写入用户的 config.toml。只移除能确认归属的内容。
use super::*;

const SERVER: &str = "codey_fastctx";
const NAMESPACE: &str = "mcp__codey_fastctx";

const RETIRED_FLAGS: &[&str] = &[
    "--codey-subagent-gate-hook-with-fastctx",
    "--codey-fastctx-route-hook",
];

pub(super) fn clean_hooks(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut document = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let events = document.get_mut("hooks")?.as_object_mut()?;
    let groups = events.get_mut("PreToolUse")?.as_array_mut()?;
    let mut changed = false;
    groups.retain_mut(|group| {
        let Some(handlers) = group
            .get_mut("hooks")
            .and_then(serde_json::Value::as_array_mut)
        else {
            return true;
        };
        let count = handlers.len();
        handlers.retain(|handler| !is_codey_handler(handler, RETIRED_FLAGS));
        changed |= count != handlers.len();
        count == 0 || !handlers.is_empty()
    });
    if !changed {
        return None;
    }
    if groups.is_empty() {
        events.remove("PreToolUse");
    }
    let mut rendered = serde_json::to_vec_pretty(&document).ok()?;
    rendered.push(b'\n');
    Some(rendered)
}

// 已发布版本中完整提示段的 SHA-256。先恢复默认命名空间，保留用户改写过的段落。
const GUIDANCE_DIGESTS: &[&str] = &[
    "e29f8f2d49db7bba5e401d8f2d26961e9c67383f985b203c66ac8672275ef824",
    "321899da55131ec61f89b175c08e7b46ce0d3e6a58a30d90bf03bfe4e5e8b4c6",
    "66ac1a7c8f0ed19fb154c42166d9eff9c0a77f00ee3d36637032975de3f2bb11",
    "5d1f4e3cda33ddf44ab7f216f58bac0da69dc5e686ed3df34233b1829f04c114",
    "4ad21d89a1c3c96e37564251254c250d69029d1e0c679aa5b6ae9dacb57c7f38",
    "ec45b8a3cbee44268831f607b7b6c4b839760b1a93c6b30a1c6d9d867d997455",
    "a0b61712ec7ab7970df01d8db0a2aaa7a33f45c41b48b5c9c7d751a8a4c99391",
    "a63bee797cbf10630271e940a9d7d1acb96f1c385646c54b7fa70c4775577407",
    "31868f21ad6e4219931274ca52a6114e12d8ab9a01441f896ea09213b1cab5a7",
    "df3a8f5e9fb50145b8727b6d22f63981afe2d1fa8e058c319ea6e53aee9fc38d",
    "94d861935ebdc89361881c2c79804083ea91ede135d48c786311aacf9d16f13f",
    "8cc92dfcae4daf9a30d611fdf46467fbb3f4b2faecd41fb35734ede3e1ed41a2",
    "dd2dc1f850a360b37a8c07f69b38491622f7b23c6ca8d2df2a1f75a12e081855",
];

fn is_owned_paragraph(paragraph: &str) -> bool {
    if !paragraph.starts_with("Codey FastCtx ") {
        return false;
    }
    let Some((namespace, _)) = paragraph
        .split('`')
        .nth(1)
        .and_then(|tool| tool.rsplit_once("__"))
    else {
        return false;
    };
    if !namespace.starts_with("mcp__") || namespace.contains(['\r', '\n']) {
        return false;
    }
    let canonical = paragraph.replace(namespace, NAMESPACE);
    GUIDANCE_DIGESTS.contains(&crate::fs_util::sha256_hex_str(&canonical).as_str())
}

fn remove_guidance(table: &mut dyn TableLike, key: &str) -> bool {
    let Some(text) = table.get(key).and_then(Item::as_str) else {
        return false;
    };
    if !text.contains("Codey FastCtx ") {
        return false;
    }
    let mut restored = text.to_owned();
    for separator in ["\n\n", "\r\n\r\n"] {
        restored = restored
            .split(separator)
            .filter(|p| !is_owned_paragraph(p))
            .collect::<Vec<_>>()
            .join(separator);
    }
    if text == restored {
        return false;
    }
    if restored.trim().is_empty() {
        table.remove(key);
    } else {
        table.insert(key, value(restored));
    }
    true
}

pub(super) fn remove_from(doc: &mut DocumentMut) -> bool {
    let mut changed = remove_guidance(doc.as_table_mut(), "developer_instructions");
    let mut reserved_in_use = false;
    if let Some(servers) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut)
        && let Some(server) = servers.get(SERVER)
    {
        if server
            .get("args")
            .and_then(Item::as_array)
            .is_some_and(|args| {
                args.len() == 1
                    && args.get(0).and_then(Value::as_str) == Some("--codey-fastctx-mcp")
            })
        {
            servers.remove(SERVER);
            changed = true;
        } else {
            reserved_in_use = true;
        }
    }
    // Item::get_mut 会为缺失的键插入占位项，清理旧配置时只查找表中已有的键。
    if let Some(features) = doc.get_mut("features").and_then(Item::as_table_like_mut) {
        if let Some(agents) = features
            .get_mut("multi_agent_v2")
            .and_then(Item::as_table_like_mut)
        {
            changed |= remove_guidance(agents, "subagent_developer_instructions");
        }
        if !reserved_in_use
            && let Some(namespaces) = features
                .get_mut("code_mode")
                .and_then(Item::as_table_like_mut)
                .and_then(|mode| mode.get_mut("direct_only_tool_namespaces"))
                .and_then(Item::as_array_mut)
        {
            let before = namespaces.len();
            namespaces.retain(|entry| entry.as_str() != Some(NAMESPACE));
            changed |= before != namespaces.len();
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUIDANCE: &str = "Codey FastCtx context tools are enabled. Prefer `mcp__codey_fastctx__read`, `mcp__codey_fastctx__grep`, and `mcp__codey_fastctx__glob` over shell commands for local file inspection. Use `mcp__codey_fastctx__replace` only for deterministic batch replacements, and follow every Complete or Partial pagination note exactly.";

    #[test]
    fn removes_only_retired_owned_sections_in_regular_and_inline_tables() {
        for servers in [
            r#"[mcp_servers]
codey_fastctx = { command = "/tmp/codey-fastctx", args = ["--codey-fastctx-mcp"] }
other = { command = "/user/fastctx" }"#,
            r#"mcp_servers = { codey_fastctx = { command = "/tmp/codey", args = ["--codey-fastctx-mcp"] }, other = { command = "/user/fastctx" } }"#,
        ] {
            let mut doc = parse_document(&format!(
                r#"
tool_output_token_limit = 16000
{servers}
[features.code_mode]
direct_only_tool_namespaces = ["mcp__other", "mcp__codey_fastctx"]
[features.multi_agent_v2]
"#
            ))
            .unwrap();
            let custom = GUIDANCE.replace(NAMESPACE, "mcp__other");
            doc["developer_instructions"] =
                value(format!("Before\n\n{GUIDANCE}\n\n{custom}\n\nAfter"));
            doc["features"]["multi_agent_v2"]["subagent_developer_instructions"] = value(GUIDANCE);
            assert!(remove_from(&mut doc));
            assert!(!remove_from(&mut doc));
            assert_eq!(
                doc["developer_instructions"].as_str(),
                Some("Before\n\nAfter")
            );
            assert!(
                doc["features"]["multi_agent_v2"]
                    .get("subagent_developer_instructions")
                    .is_none()
            );
            assert!(doc["mcp_servers"].get(SERVER).is_none());
            assert_eq!(
                doc["mcp_servers"]["other"]["command"].as_str(),
                Some("/user/fastctx")
            );
            assert_eq!(doc["tool_output_token_limit"].as_integer(), Some(16000));
            let names = doc["features"]["code_mode"]["direct_only_tool_namespaces"]
                .as_array()
                .unwrap();
            assert_eq!(names.len(), 1);
            assert_eq!(names.get(0).and_then(Value::as_str), Some("mcp__other"));
        }
    }

    #[test]
    fn removing_retired_guidance_does_not_create_code_mode() {
        for config in [
            "[features]\nhooks = true\n",
            "features = { hooks = true }\n",
        ] {
            let mut doc = parse_document(config).unwrap();
            doc["developer_instructions"] = value(GUIDANCE);
            assert!(remove_from(&mut doc));
            assert_eq!(doc.to_string(), config);
        }
    }

    #[test]
    fn retired_guidance_with_windows_line_endings_is_removed_only_when_unmodified() {
        let custom = GUIDANCE.replace(NAMESPACE, "mcp__user__tools");
        let edited = custom.replace("Prefer", "Avoid");
        let mut doc = DocumentMut::new();
        doc["developer_instructions"] = value(format!("Before\r\n\r\n{custom}\r\n\r\n{edited}"));
        assert!(remove_from(&mut doc));
        assert_eq!(
            doc["developer_instructions"].as_str().unwrap(),
            format!("Before\r\n\r\n{edited}")
        );
        assert!(!remove_from(&mut doc));
    }

    #[test]
    fn preserves_user_replacements_and_partial_paragraphs_but_removes_orphan_namespace() {
        let mut doc = parse_document(
            r#"
[mcp_servers.codey_fastctx]
command = "/user/server"
args = ["serve"]
[features.code_mode]
direct_only_tool_namespaces = ["mcp__codey_fastctx", "mcp__user"]
"#,
        )
        .unwrap();
        doc["developer_instructions"] = value(format!("User prefix {GUIDANCE} user suffix"));
        let original = doc.to_string();
        assert!(!remove_from(&mut doc));
        assert_eq!(doc.to_string(), original);
        doc.remove("mcp_servers");
        assert!(remove_from(&mut doc));
        assert_eq!(
            doc["features"]["code_mode"]["direct_only_tool_namespaces"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(
            doc["developer_instructions"]
                .as_str()
                .unwrap()
                .contains(GUIDANCE)
        );
    }
}
