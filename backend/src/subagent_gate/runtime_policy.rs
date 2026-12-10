//! Serialization and durable storage for the runtime subagent policy.
//!
//! Hook authorization decisions stay in the parent gate module; this module
//! owns only the policy and pending-update wire formats.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{
    RUNTIME_SUBAGENT_POLICY_FILE, RUNTIME_SUBAGENT_POLICY_PENDING_FILE,
    RUNTIME_SUBAGENT_POLICY_SCHEMA_VERSION, STATE_DIRECTORY,
};

const PENDING_POLICY_TTL_MS: u64 = 60_000;

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RuntimeSubagentPolicy {
    pub(super) schema_version: u32,
    pub(super) roles: BTreeMap<String, crate::config::SubagentRoleConfig>,
    pub(super) runtime_agent_hashes: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeSubagentPolicyUpdate {
    schema_version: u32,
    target_policy_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at_ms: Option<u64>,
}

pub(crate) fn runtime_subagent_policy_paths(home: &Path) -> (PathBuf, PathBuf) {
    let state_root = home.join(STATE_DIRECTORY);
    (
        state_root.join(RUNTIME_SUBAGENT_POLICY_FILE),
        state_root.join(RUNTIME_SUBAGENT_POLICY_PENDING_FILE),
    )
}

pub(crate) fn runtime_subagent_policy_bytes(
    roles: &BTreeMap<String, crate::config::SubagentRoleConfig>,
    runtime_agent_hashes: &BTreeMap<String, String>,
) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(&RuntimeSubagentPolicy {
        schema_version: RUNTIME_SUBAGENT_POLICY_SCHEMA_VERSION,
        roles: roles.clone(),
        runtime_agent_hashes: runtime_agent_hashes.clone(),
    })
    .context("序列化 Codey 子代理运行时策略失败")
}

pub(crate) fn begin_runtime_subagent_policy_update(
    home: &Path,
    roles: &BTreeMap<String, crate::config::SubagentRoleConfig>,
    runtime_agent_hashes: &BTreeMap<String, String>,
) -> Result<()> {
    let (_, pending_path) = runtime_subagent_policy_paths(home);
    let target = runtime_subagent_policy_bytes(roles, runtime_agent_hashes)?;
    let pending = serde_json::to_vec_pretty(&RuntimeSubagentPolicyUpdate {
        schema_version: RUNTIME_SUBAGENT_POLICY_SCHEMA_VERSION,
        target_policy_sha256: crate::fs_util::sha256_hex(&target),
        owner_pid: Some(std::process::id()),
        created_at_ms: Some(now_unix_ms()),
    })
    .context("序列化 Codey 子代理运行时更新标记失败")?;
    crate::fs_util::atomic_write_private_with_parent(&pending_path, &pending).with_context(|| {
        format!(
            "写入 Codey 子代理运行时更新标记失败：{}",
            pending_path.display()
        )
    })
}

pub(crate) fn commit_runtime_subagent_policy(
    home: &Path,
    roles: &BTreeMap<String, crate::config::SubagentRoleConfig>,
    runtime_agent_hashes: &BTreeMap<String, String>,
) -> Result<()> {
    let (policy_path, pending_path) = runtime_subagent_policy_paths(home);
    let policy = runtime_subagent_policy_bytes(roles, runtime_agent_hashes)?;
    crate::fs_util::atomic_write_private_with_parent(&policy_path, &policy)
        .with_context(|| format!("写入 Codey 子代理运行时策略失败：{}", policy_path.display()))?;
    remove_optional_runtime_policy_file(&pending_path)
}

/// 判断策略更新标记是否仍由存活进程在 TTL 内持有；若写进程已崩溃或超时，
/// 自动清理孤儿标记以免永久锁死所有子代理派发。
pub(super) fn is_active_runtime_policy_update(pending_path: &Path) -> Result<bool> {
    let Some(bytes) = read_optional_runtime_policy_file(pending_path)? else {
        return Ok(false);
    };
    if let Ok(update) = serde_json::from_slice::<RuntimeSubagentPolicyUpdate>(&bytes) {
        let owner_dead = update
            .owner_pid
            .is_some_and(|pid| !crate::maintenance_lock::process_is_running(pid));
        let expired = update
            .created_at_ms
            .is_some_and(|ts| now_unix_ms().saturating_sub(ts) > PENDING_POLICY_TTL_MS);
        if owner_dead || expired {
            let _ = remove_optional_runtime_policy_file(pending_path);
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn runtime_subagent_policy_matches(
    home: &Path,
    roles: &BTreeMap<String, crate::config::SubagentRoleConfig>,
    runtime_agent_hashes: &BTreeMap<String, String>,
) -> Result<bool> {
    let (policy_path, pending_path) = runtime_subagent_policy_paths(home);
    if is_active_runtime_policy_update(&pending_path)? {
        return Ok(false);
    }
    let Some(actual) = read_optional_runtime_policy_file(&policy_path)? else {
        return Ok(false);
    };
    Ok(actual == runtime_subagent_policy_bytes(roles, runtime_agent_hashes)?)
}

pub(crate) fn clear_runtime_subagent_policy(home: &Path) -> Result<()> {
    let (policy_path, pending_path) = runtime_subagent_policy_paths(home);
    remove_optional_runtime_policy_file(&pending_path)?;
    remove_optional_runtime_policy_file(&policy_path)
}

pub(super) fn read_optional_runtime_policy_file(path: &Path) -> Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "Codey 子代理运行时策略状态不是可信普通文件：{}",
        path.display()
    );
    crate::fs_util::read_bounded(path, 256 * 1024)
        .map(Some)
        .with_context(|| format!("读取 Codey 子代理运行时策略状态失败：{}", path.display()))
}

fn remove_optional_runtime_policy_file(path: &Path) -> Result<()> {
    crate::fs_util::remove_file_if_exists(path)
        .with_context(|| format!("清理 Codey 子代理运行时策略状态失败：{}", path.display()))
}
