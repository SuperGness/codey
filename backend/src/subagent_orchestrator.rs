use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::subagent::api::{TokenUsage, TraceContext};
use crate::subagent::lifecycle::{ExecutionOutcome, ExecutionPhase as ReservationState};
use crate::subagent::protocol::{AgentState, InterruptAcknowledgement};
use crate::subagent::rules::{self, RuleActor, RuleContext, RuleEffect, ToolClass};
use crate::subagent::telemetry::{
    ExecutionStatus, SubagentTraceEvent, TraceEventKind, TraceRecorder,
};

mod contract;
mod identity;
#[cfg(test)]
mod scheduling_tests;

use contract::*;
pub(crate) use identity::resolve_verified_subagent_transcript;
use identity::*;

pub(crate) const POST_TOOL_HOOK_MATCHER: &str = "*";

const LEDGER_SCHEMA_VERSION: u32 = 19;
const MIN_LEDGER_SCHEMA_VERSION: u32 = 16;
const LEDGER_FILE: &str = "orchestrator-ledger-v1.json";
const LEDGER_LOCK_FILE: &str = "orchestrator-ledger-v1.lock";
const CONCURRENCY_LIMIT: usize = 2;
const MAX_RESERVATIONS_PER_LEDGER: usize = 1_024;
const DUPLICATE_TASK_ID_ERROR_CODE: &str = "CODEY_SUBAGENT_DUPLICATE_TASK_ID";
const LEDGER_CAPACITY_ERROR_CODE: &str = "CODEY_SUBAGENT_LEDGER_CAPACITY";
const FOLLOWUP_REQUIRES_ACTIVE_ATTEMPT_ERROR_CODE: &str =
    "CODEY_SUBAGENT_FOLLOWUP_REQUIRES_ACTIVE_ATTEMPT";
const UNBOUND_ATTEMPT_ERROR_CODE: &str = "CODEY_SUBAGENT_UNBOUND_ATTEMPT";
const AGENT_ID_COLLISION_ERROR_CODE: &str = "CODEY_SUBAGENT_AGENT_ID_COLLISION";
const STALE_RUNTIME_ERROR_CODE: &str = "CODEY_SUBAGENT_STALE_RUNTIME_EVENT";
const CONCURRENCY_LIMIT_ERROR_CODE: &str = "CODEY_SUBAGENT_CONCURRENCY_LIMIT";
const MAX_RETIRED_RUNTIME_IDS: usize = 1_024;
const LEDGER_LOCK_TIMEOUT_MILLIS: u64 = 250;
const LEDGER_LOCK_RETRY_MILLIS: u64 = 5;
const MAX_TRANSCRIPT_METADATA_LINE_BYTES: usize = 1024 * 1024;
const MAX_SPAWN_RESPONSE_JSON_BYTES: usize = 64 * 1024;
const MAX_LEDGER_BYTES: u64 = 4 * 1024 * 1024;
const MAX_QUARANTINE_FILES_PER_SESSION: usize = 3;
const MAX_FOLLOWUPS_PER_ATTEMPT: u32 = 3;
// The provider starts the resumed turn while the followup call returns; an
// undelivered followup simply lets the request lapse.
pub(crate) const RESUME_REQUEST_GRACE_MILLIS: u64 = 120_000;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct SessionLedger {
    schema_version: u32,
    runtime_id_hash: String,
    #[serde(default = "default_runtime_generation")]
    runtime_generation: u64,
    #[serde(default)]
    retired_runtime_id_hashes: BTreeSet<String>,
    session_id_hash: String,
    revision: u64,
    created_at_ms: u64,
    updated_at_ms: u64,
    #[serde(default)]
    issued_task_ids: BTreeSet<String>,
    #[serde(default = "default_fencing_token")]
    next_fencing_token: u64,
    reservations: BTreeMap<String, Reservation>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RootHookContext<'a> {
    workspace_root: Option<&'a str>,
    active_agents: usize,
    now_ms: u64,
    root_turn_id: Option<&'a str>,
}

impl<'a> RootHookContext<'a> {
    pub(crate) fn new(workspace_root: Option<&'a str>, active_agents: usize, now_ms: u64) -> Self {
        Self {
            workspace_root,
            active_agents,
            now_ms,
            root_turn_id: None,
        }
    }

    pub(crate) fn with_turn_id(mut self, turn_id: Option<&'a str>) -> Self {
        self.root_turn_id = turn_id;
        self
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Reservation {
    task_id: String,
    #[serde(default = "default_runtime_generation")]
    runtime_generation: u64,
    #[serde(default)]
    origin_runtime_id_hash: String,
    role: String,
    workspace_root: Option<String>,
    state: ReservationState,
    #[serde(default)]
    outcome: ExecutionOutcome,
    agent_id_hash: Option<String>,
    created_at_ms: u64,
    updated_at_ms: u64,
    #[serde(default)]
    trace_id: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    started_at_ms: Option<u64>,
    #[serde(default)]
    completed_at_ms: Option<u64>,
    #[serde(default)]
    token_usage: Option<TokenUsage>,
    #[serde(default)]
    error_message: Option<String>,
    #[serde(default)]
    attempt_id: String,
    #[serde(default)]
    fencing_token: u64,
    #[serde(default)]
    policy_revision: u64,
    #[serde(default)]
    fenced_at_ms: Option<u64>,
    #[serde(default)]
    spawn_failed: bool,
    #[serde(default)]
    pending_init_observed_at_ms: Option<u64>,
    #[serde(default)]
    followup_count: u32,
    /// Identity kept after settlement so a resumed turn can rebind safely.
    #[serde(default)]
    last_agent_id_hash: Option<String>,
    /// A followup to a settled attempt was admitted; the attempt reopens on
    /// the first proof that the provider delivered it.
    #[serde(default)]
    resume_requested_at_ms: Option<u64>,
    #[serde(default)]
    interrupt_requested: bool,
    /// Hash of the delegating root turn that admitted this attempt.
    #[serde(default)]
    root_turn_id_hash: Option<String>,
    /// Latest cumulative usage for one child turn. The per-turn map below
    /// retains earlier turns across followups without adding them together.
    #[serde(default)]
    current_turn_id_hash: Option<String>,
    /// 已结束轮的哈希只用于拒绝迟到事件，允许明确归属的新轮重新绑定。
    #[serde(default)]
    retired_turn_id_hashes: BTreeSet<String>,
    #[serde(default)]
    usage_by_turn: BTreeMap<String, TokenUsage>,
    #[serde(default)]
    current_turn_queued_at_ms: Option<u64>,
    #[serde(default)]
    current_turn_started_at_ms: Option<u64>,
}

#[derive(Clone, Debug)]
struct TerminalTaskObservation {
    outcome: ExecutionOutcome,
    turn_hash: Option<String>,
}

impl Reservation {
    /// A successful attempt from this runtime can take another turn through
    /// `followup_task`; interrupted, failed or exhausted attempts cannot.
    fn resumable(&self, runtime_generation: u64) -> bool {
        self.state == ReservationState::Terminal
            && self.outcome == ExecutionOutcome::Succeeded
            && !self.spawn_failed
            && !self.interrupt_requested
            && self.followup_count < MAX_FOLLOWUPS_PER_ATTEMPT
            && self.runtime_generation == runtime_generation
            && (self.agent_id_hash.is_some() || self.last_agent_id_hash.is_some())
    }

    fn resume_pending(&self, now_ms: u64) -> bool {
        self.state == ReservationState::Terminal
            && self
                .resume_requested_at_ms
                .is_some_and(|at| now_ms.saturating_sub(at) <= RESUME_REQUEST_GRACE_MILLIS)
    }

    fn reopen_for_followup(&mut self, now_ms: u64) {
        self.state = ReservationState::Running;
        self.outcome = ExecutionOutcome::Unknown;
        self.fenced_at_ms = None;
        self.completed_at_ms = None;
        self.error_message = None;
        self.pending_init_observed_at_ms = None;
        self.resume_requested_at_ms = None;
        self.token_usage = None;
        self.current_turn_queued_at_ms = Some(now_ms);
        self.current_turn_started_at_ms = None;
        if let Some(previous) = self.current_turn_id_hash.clone() {
            self.retired_turn_id_hashes.insert(previous);
        }
        if self.agent_id_hash.is_none() {
            self.agent_id_hash = self.last_agent_id_hash.clone();
        }
        self.updated_at_ms = now_ms;
    }

    fn followup_turn_is_unresolved(&self) -> bool {
        self.followup_count > 0
            && self.state.is_active()
            && self.current_turn_started_at_ms.is_none()
    }

    fn accepts_explicit_turn(&self, turn_hash: &str) -> bool {
        if self.retired_turn_id_hashes.contains(turn_hash) {
            return false;
        }
        if self.state == ReservationState::Terminal
            && self.outcome == ExecutionOutcome::Succeeded
            && self.resume_requested_at_ms.is_none()
        {
            return true;
        }
        if self.followup_turn_is_unresolved() {
            return true;
        }
        match self.current_turn_id_hash.as_deref() {
            Some(current) => current == turn_hash,
            // The first child turn can be established by its authoritative
            // start or terminal observation when no hook turn was available.
            None => true,
        }
    }

    fn accepts_anonymous_turn(&self) -> bool {
        !self.followup_turn_is_unresolved()
    }

    fn accepts_terminal_turn(&self, turn_hash: Option<&str>) -> bool {
        turn_hash.map_or_else(
            || self.accepts_anonymous_turn(),
            |turn_hash| self.accepts_explicit_turn(turn_hash),
        )
    }

    fn bind_explicit_turn(&mut self, turn_hash: &str, now_ms: u64) -> bool {
        let unresolved = self.followup_turn_is_unresolved();
        if !self.accepts_explicit_turn(turn_hash) {
            return false;
        }
        let mut changed = false;
        if self.current_turn_id_hash.as_deref() != Some(turn_hash) {
            if let Some(previous) = self.current_turn_id_hash.replace(turn_hash.to_string()) {
                self.retired_turn_id_hashes.insert(previous);
            }
            self.current_turn_queued_at_ms = self
                .resume_requested_at_ms
                .take()
                .or(self.current_turn_queued_at_ms)
                .or(Some(now_ms));
            self.current_turn_started_at_ms = Some(now_ms);
            changed = true;
        }
        if unresolved {
            self.resume_requested_at_ms = None;
            self.current_turn_started_at_ms.get_or_insert(now_ms);
            changed = true;
        }
        if changed {
            self.token_usage = self.usage_by_turn.get(turn_hash).cloned();
            self.updated_at_ms = now_ms;
        }
        changed
    }

    fn bind_anonymous_turn(&mut self, now_ms: u64) -> bool {
        if !self.followup_turn_is_unresolved() && self.resume_requested_at_ms.is_none() {
            return false;
        }
        self.resume_requested_at_ms = None;
        if let Some(previous) = self.current_turn_id_hash.take() {
            self.retired_turn_id_hashes.insert(previous);
        }
        self.current_turn_queued_at_ms = self.current_turn_queued_at_ms.or(Some(now_ms));
        self.current_turn_started_at_ms = Some(now_ms);
        self.token_usage = None;
        self.updated_at_ms = now_ms;
        true
    }
}

fn merge_cumulative_usage(current: &TokenUsage, observed: TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: current.input_tokens.max(observed.input_tokens),
        output_tokens: current.output_tokens.max(observed.output_tokens),
        cached_tokens: current.cached_tokens.max(observed.cached_tokens),
        reasoning_tokens: current.reasoning_tokens.max(observed.reasoning_tokens),
    }
}

const fn default_fencing_token() -> u64 {
    1
}

const fn default_runtime_generation() -> u64 {
    1
}

struct LedgerStore {
    lock: File,
    ledger_path: PathBuf,
}

impl LedgerStore {
    fn open(state_root: &Path, session_id: &str) -> Result<Self> {
        fs::create_dir_all(state_root).with_context(|| {
            format!(
                "创建 Codey 子代理编排状态目录失败：{}",
                state_root.display()
            )
        })?;
        let session_hash = hash_component(session_id);
        let session_dir = state_root.join(&session_hash);
        // The ledger is per session; other sessions only read it through
        // atomic-write snapshots, so the lock lives next to it instead of at
        // the state root where every window would queue behind each other.
        let lock_path = session_dir.join(LEDGER_LOCK_FILE);
        // Idle session directories are swept in the background. Retry when the
        // lock we obtained belongs to a file that was removed meanwhile.
        let mut attempts = 0;
        let lock = loop {
            fs::create_dir_all(&session_dir).with_context(|| {
                format!(
                    "创建 Codey 子代理会话状态目录失败：{}",
                    session_dir.display()
                )
            })?;
            let lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&lock_path)
                .with_context(|| {
                    format!("打开 Codey 子代理编排账本锁失败：{}", lock_path.display())
                })?;
            crate::fs_util::acquire_exclusive_lock_with_timeout(
                &lock,
                &lock_path,
                Duration::from_millis(LEDGER_LOCK_TIMEOUT_MILLIS),
                Duration::from_millis(LEDGER_LOCK_RETRY_MILLIS),
                || {
                    format!(
                        "获取 Codey 子代理编排账本锁超时（{} ms）：{}",
                        LEDGER_LOCK_TIMEOUT_MILLIS,
                        lock_path.display()
                    )
                },
                || format!("获取 Codey 子代理编排账本锁失败：{}", lock_path.display()),
            )?;
            if crate::fs_util::locked_file_matches_path(&lock, &lock_path) {
                break lock;
            }
            attempts += 1;
            anyhow::ensure!(
                attempts < 3,
                "Codey 子代理编排账本锁文件被反复替换：{}",
                lock_path.display()
            );
        };
        cleanup_stale_ledger_temps(&session_dir)?;
        Ok(Self {
            lock,
            ledger_path: session_dir.join(LEDGER_FILE),
        })
    }

    fn load(
        &self,
        runtime_id: &str,
        session_id: &str,
        now_ms: u64,
    ) -> Result<Option<SessionLedger>> {
        let Some(bytes) = self.read_bytes()? else {
            return Ok(None);
        };
        let mut ledger: SessionLedger = serde_json::from_slice(&bytes).with_context(|| {
            format!(
                "解析 Codey 子代理编排账本失败：{}",
                self.ledger_path.display()
            )
        })?;
        let mut changed = validate_ledger(&mut ledger)?;
        let session_id_hash = hash_component(session_id);
        anyhow::ensure!(
            ledger.session_id_hash == session_id_hash,
            "Codey 子代理编排账本会话标识不一致"
        );
        let runtime_id_hash = hash_component(runtime_id);
        if ledger.runtime_id_hash != runtime_id_hash
            && ledger.retired_runtime_id_hashes.contains(&runtime_id_hash)
        {
            anyhow::bail!(
                "{STALE_RUNTIME_ERROR_CODE}: 收到已退役 runtime 的迟到子代理事件；已拒绝反向接管当前账本"
            );
        }
        if ledger.runtime_id_hash != runtime_id_hash {
            anyhow::ensure!(
                ledger.retired_runtime_id_hashes.len() < MAX_RETIRED_RUNTIME_IDS,
                "{STALE_RUNTIME_ERROR_CODE}: Codey 子代理账本记录的退役 runtime 已达到安全上限 {MAX_RETIRED_RUNTIME_IDS}"
            );
            anyhow::ensure!(
                ledger.runtime_generation < u64::MAX,
                "Codey 子代理 runtime generation 已耗尽"
            );
            let retired_runtime_id_hash = ledger.runtime_id_hash.clone();
            ledger.reservations.retain(|_, reservation| {
                // Failed spawn attempts never became provider-owned work and can
                // keep the legacy cross-runtime cleanup behavior. Every admitted
                // attempt remains as a settled tombstone so task/agent identity,
                // fencing and batch history cannot be replayed after a restart.
                !reservation.spawn_failed
            });
            for reservation in ledger.reservations.values_mut() {
                if reservation.state.is_active() {
                    reservation.state = ReservationState::Recovered;
                    if reservation.outcome == ExecutionOutcome::Unknown {
                        reservation.outcome = ExecutionOutcome::Lost;
                    }
                    reservation.updated_at_ms = now_ms;
                    reservation.completed_at_ms.get_or_insert(now_ms);
                    reservation.fenced_at_ms.get_or_insert(now_ms);
                    reservation.error_message.get_or_insert_with(|| {
                        "runtime generation changed before an authoritative successful outcome"
                            .to_string()
                    });
                }
                reservation.pending_init_observed_at_ms = None;
            }
            ledger
                .retired_runtime_id_hashes
                .insert(retired_runtime_id_hash);
            ledger.runtime_id_hash = runtime_id_hash;
            ledger.runtime_generation += 1;
            ledger.issued_task_ids = ledger.reservations.keys().cloned().collect();
            ledger.updated_at_ms = now_ms;
            changed = true;
        }
        validate_unique_agent_bindings(&ledger)?;
        if changed {
            self.save(&mut ledger, now_ms)?;
        }
        self.cleanup_retired_runtime_state(&ledger.retired_runtime_id_hashes)?;
        Ok(Some(ledger))
    }

    fn read_bytes(&self) -> Result<Option<Vec<u8>>> {
        match fs::symlink_metadata(&self.ledger_path) {
            Ok(metadata) => anyhow::ensure!(
                metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.len() <= MAX_LEDGER_BYTES,
                "Codey 子代理编排账本不是可信的有界普通文件：{}",
                self.ledger_path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        crate::fs_util::read_bounded(&self.ledger_path, MAX_LEDGER_BYTES)
            .map(Some)
            .with_context(|| {
                format!(
                    "读取 Codey 子代理编排账本失败：{}",
                    self.ledger_path.display()
                )
            })
    }

    fn save(&self, ledger: &mut SessionLedger, now_ms: u64) -> Result<()> {
        // Never persist a state that the next Hook invocation would reject on
        // load. This also protects future write paths from bypassing
        // identity, capacity, or generation invariants.
        let _ = validate_ledger(ledger)?;
        validate_unique_agent_bindings(ledger)?;
        let parent = self
            .ledger_path
            .parent()
            .context("Codey 子代理编排账本缺少父目录")?;
        fs::create_dir_all(parent)
            .with_context(|| format!("创建 Codey 子代理编排账本目录失败：{}", parent.display()))?;
        ledger.revision = ledger.revision.saturating_add(1);
        ledger.updated_at_ms = now_ms;
        let bytes = serde_json::to_vec(ledger).context("序列化 Codey 子代理编排账本失败")?;
        anyhow::ensure!(
            bytes.len() as u64 <= MAX_LEDGER_BYTES,
            "子代理账本超过容量限制，保留原有记录"
        );
        crate::fs_util::atomic_write_private(&self.ledger_path, &bytes).with_context(|| {
            format!(
                "原子替换 Codey 子代理编排账本失败：{}",
                self.ledger_path.display()
            )
        })
    }

    fn cleanup_retired_runtime_state(
        &self,
        retired_runtime_id_hashes: &BTreeSet<String>,
    ) -> Result<()> {
        if retired_runtime_id_hashes.is_empty() {
            return Ok(());
        }
        let session_dir = self
            .ledger_path
            .parent()
            .context("Codey 子代理编排账本缺少父目录")?;
        let entries = match fs::read_dir(session_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "读取 Codey 子代理退役 runtime 状态失败：{}",
                        session_dir.display()
                    )
                });
            }
        };
        let prefixes = retired_runtime_id_hashes
            .iter()
            .map(|runtime_id_hash| format!("{runtime_id_hash}-"))
            .collect::<Vec<_>>();
        for entry in entries {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            if !prefixes.iter().any(|prefix| file_name.starts_with(prefix)) {
                continue;
            }
            fs::remove_file(entry.path()).with_context(|| {
                format!(
                    "清理 Codey 子代理退役 runtime 状态失败：{}",
                    entry.path().display()
                )
            })?;
        }
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        match fs::remove_file(&self.ledger_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "删除 Codey 子代理编排账本失败：{}",
                        self.ledger_path.display()
                    )
                });
            }
        }
        if let Some(parent) = self.ledger_path.parent() {
            match fs::remove_dir(parent) {
                Ok(()) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                    ) => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("清理 Codey 子代理编排账本目录失败：{}", parent.display())
                    });
                }
            }
        }
        Ok(())
    }

    // SessionEnd 不带 runtime 归属信息；代次不一致且仍有活动 attempt 时
    // 保留账本，交给所属代次或恢复逻辑处理，其余情况照常删除。
    fn remove_for_session_end(
        &self,
        runtime_id: &str,
        session_id: &str,
        now_ms: u64,
    ) -> Result<()> {
        let Some(bytes) = self.read_bytes()? else {
            return self.remove();
        };
        let mut ledger = match serde_json::from_slice::<SessionLedger>(&bytes) {
            Ok(ledger) if ledger.session_id_hash == hash_component(session_id) => ledger,
            Ok(_) => {
                self.quarantine_corrupt_ledger(&bytes, "会话标识不一致")?;
                return Ok(());
            }
            Err(error) => {
                self.quarantine_corrupt_ledger(&bytes, &format!("JSON 无法解析：{error}"))?;
                return Ok(());
            }
        };
        let runtime_id_hash = hash_component(runtime_id);
        if ledger.retired_runtime_id_hashes.contains(&runtime_id_hash) {
            // A retired process may deliver SessionEnd after a newer runtime has
            // already migrated and reopened the batch decision. It must not
            // delete the current owner's tombstones or decision state.
            return Ok(());
        }
        if ledger_has_outstanding(&ledger) && ledger.runtime_id_hash != runtime_id_hash {
            return Ok(());
        }
        if ledger_has_outstanding(&ledger) {
            let active_tasks = ledger
                .reservations
                .iter()
                .filter(|(_, reservation)| reservation.state.is_active())
                .map(|(task_id, _)| task_id.clone())
                .collect::<BTreeSet<_>>();
            if !active_tasks.is_empty() {
                fence_identity_conflict(
                    &mut ledger,
                    &active_tasks,
                    now_ms,
                    "SessionEnd arrived before an authoritative terminal outcome",
                );
            }
            self.save(&mut ledger, now_ms)?;
            return Ok(());
        }
        self.remove()
    }

    fn quarantine_corrupt_ledger(&self, bytes: &[u8], reason: &str) -> Result<()> {
        let digest = hash_component_bytes(bytes);
        let quarantine_path = self.ledger_path.with_file_name(format!(
            "orchestrator-ledger-v1.corrupt-{}.json",
            &digest[..16]
        ));
        if quarantine_path.exists() {
            anyhow::ensure!(
                fs::read(&quarantine_path).ok().as_deref() == Some(bytes),
                "Codey 子代理损坏账本隔离目标冲突：{}",
                quarantine_path.display()
            );
            fs::remove_file(&self.ledger_path).with_context(|| {
                format!(
                    "移除已留存副本的 Codey 子代理损坏账本失败：{}",
                    self.ledger_path.display()
                )
            })?;
        } else {
            fs::rename(&self.ledger_path, &quarantine_path).with_context(|| {
                format!(
                    "隔离 Codey 子代理损坏账本失败：{} -> {}",
                    self.ledger_path.display(),
                    quarantine_path.display()
                )
            })?;
        }
        eprintln!(
            "Codey 已隔离不可读的子代理账本（{reason}）：{}",
            quarantine_path.display()
        );
        cleanup_old_quarantines(
            self.ledger_path
                .parent()
                .context("Codey 子代理编排账本缺少父目录")?,
        )?;
        Ok(())
    }
}

const LEDGER_TEMP_PREFIX: &str = ".orchestrator-ledger-v1.json.codey-";

fn cleanup_stale_ledger_temps(session_dir: &Path) -> Result<()> {
    let entries = match fs::read_dir(session_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(LEDGER_TEMP_PREFIX) && name.ends_with(".tmp"))
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

fn cleanup_old_quarantines(session_dir: &Path) -> Result<()> {
    let mut quarantines = fs::read_dir(session_dir)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && entry.file_name().to_str().is_some_and(|name| {
                    name.starts_with("orchestrator-ledger-v1.corrupt-") && name.ends_with(".json")
                })
        })
        .map(|entry| {
            let modified = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (modified, entry.path())
        })
        .collect::<Vec<_>>();
    quarantines.sort();
    let remove_count = quarantines
        .len()
        .saturating_sub(MAX_QUARANTINE_FILES_PER_SESSION);
    for (_, path) in quarantines.into_iter().take(remove_count) {
        fs::remove_file(path)?;
    }
    Ok(())
}

impl Drop for LedgerStore {
    fn drop(&mut self) {
        let _ = self.lock.unlock();
    }
}

impl SessionLedger {
    fn new(runtime_id: &str, session_id: &str, now_ms: u64) -> Self {
        Self {
            schema_version: LEDGER_SCHEMA_VERSION,
            runtime_id_hash: hash_component(runtime_id),
            runtime_generation: 1,
            retired_runtime_id_hashes: BTreeSet::new(),
            session_id_hash: hash_component(session_id),
            revision: 0,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            issued_task_ids: BTreeSet::new(),
            next_fencing_token: 1,
            reservations: BTreeMap::new(),
        }
    }
}

/// Repairs derivable fields (issued task ids, next fencing token) and rejects
/// ledgers that violate the identity, capacity or generation invariants.
/// Migration keeps active reservations, identities and capabilities intact.
fn validate_ledger(ledger: &mut SessionLedger) -> Result<bool> {
    anyhow::ensure!(
        (MIN_LEDGER_SCHEMA_VERSION..=LEDGER_SCHEMA_VERSION).contains(&ledger.schema_version),
        "Codey 子代理编排账本版本不受支持：{}；请先用原版本结算活动子代理，再重试升级",
        ledger.schema_version
    );
    let mut changed = false;
    let before = ledger.issued_task_ids.len();
    ledger
        .issued_task_ids
        .extend(ledger.reservations.keys().cloned());
    changed |= ledger.issued_task_ids.len() != before;
    let required_next = ledger
        .reservations
        .values()
        .map(|reservation| reservation.fencing_token)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1);
    if ledger.next_fencing_token < required_next {
        ledger.next_fencing_token = required_next;
        changed = true;
    }
    anyhow::ensure!(
        ledger.runtime_generation > 0,
        "Codey 子代理账本缺少有效 runtime generation"
    );
    anyhow::ensure!(
        is_canonical_hash(&ledger.runtime_id_hash),
        "Codey 子代理账本当前 runtime 哈希格式无效"
    );
    anyhow::ensure!(
        ledger.retired_runtime_id_hashes.len() <= MAX_RETIRED_RUNTIME_IDS,
        "Codey 子代理账本退役 runtime 数量无效：{}",
        ledger.retired_runtime_id_hashes.len()
    );
    anyhow::ensure!(
        ledger
            .retired_runtime_id_hashes
            .iter()
            .all(|runtime_id_hash| is_canonical_hash(runtime_id_hash)),
        "Codey 子代理账本包含格式无效的退役 runtime 哈希"
    );
    anyhow::ensure!(
        !ledger
            .retired_runtime_id_hashes
            .contains(&ledger.runtime_id_hash),
        "Codey 子代理账本当前 runtime 同时被标记为已退役"
    );
    for reservation in ledger.reservations.values() {
        anyhow::ensure!(
            reservation.fencing_token > 0 && !reservation.attempt_id.is_empty(),
            "Codey 子代理编排账本缺少有效 attempt/fencing 元数据"
        );
        anyhow::ensure!(
            reservation.runtime_generation > 0
                && reservation.runtime_generation <= ledger.runtime_generation
                && is_canonical_hash(&reservation.origin_runtime_id_hash),
            "Codey 子代理编排账本缺少有效的 attempt runtime 归属"
        );
        anyhow::ensure!(
            (reservation.runtime_generation == ledger.runtime_generation
                && reservation.origin_runtime_id_hash == ledger.runtime_id_hash)
                || (reservation.runtime_generation < ledger.runtime_generation
                    && ledger
                        .retired_runtime_id_hashes
                        .contains(&reservation.origin_runtime_id_hash)),
            "Codey 子代理编排账本的 attempt runtime 代次与归属不一致"
        );
        anyhow::ensure!(
            !reservation.state.is_active()
                || (reservation.runtime_generation == ledger.runtime_generation
                    && reservation.origin_runtime_id_hash == ledger.runtime_id_hash),
            "Codey 子代理编排账本包含跨 runtime generation 的活动 attempt"
        );
        anyhow::ensure!(
            reservation.state.is_settled() || reservation.outcome == ExecutionOutcome::Unknown,
            "Codey 子代理编排账本的活动 phase 带有终态 outcome"
        );
        anyhow::ensure!(
            reservation.state.is_active() || reservation.pending_init_observed_at_ms.is_none(),
            "Codey 子代理编排账本的终态 reservation 带有 PendingInit 观察时间"
        );
    }
    if ledger.schema_version != LEDGER_SCHEMA_VERSION {
        ledger.schema_version = LEDGER_SCHEMA_VERSION;
        changed = true;
    }
    Ok(changed)
}

fn is_canonical_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn concurrency_denial(ledger: &SessionLedger, active_agents: usize, now_ms: u64) -> Option<String> {
    let tracked_active = ledger
        .reservations
        .values()
        .filter(|reservation| {
            (reservation.state.is_active() && !reservation.spawn_failed)
                || reservation.resume_pending(now_ms)
        })
        .collect::<Vec<_>>();
    let tracked_active_count = tracked_active.len();
    let observed_active = active_agents.max(tracked_active_count);
    if observed_active < CONCURRENCY_LIMIT {
        return None;
    }
    Some(format!(
        "{CONCURRENCY_LIMIT_ERROR_CODE}: Codey 子代理并发门禁：当前已有 {observed_active} 个活动代理，达到并发上限 {CONCURRENCY_LIMIT}。请先等待任一活动代理进入终态后再派发；该限制只约束同时运行数量，不限制后续批次或累计派发次数。"
    ))
}

fn recorded_delegation_count(ledger: &SessionLedger) -> usize {
    ledger.reservations.len().max(ledger.issued_task_ids.len())
}

fn ledger_capacity_denial(ledger: &SessionLedger) -> Option<String> {
    let recorded_tasks = recorded_delegation_count(ledger);
    if recorded_tasks < MAX_RESERVATIONS_PER_LEDGER {
        return None;
    }
    Some(format!(
        "{LEDGER_CAPACITY_ERROR_CODE}: Codey 本轮子代理账本已记录 {recorded_tasks} 个任务，达到安全上限 {MAX_RESERVATIONS_PER_LEDGER}。为保持任务 ID 防重放，Codey 不会静默删除历史记录；请停止继续派生，完成当前工作并通过 Stop 结算本轮。旧账本仍可读取，但在结算前不会继续增长。"
    ))
}

#[cfg(test)]
pub(crate) fn pre_spawn(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    active_agents: usize,
    now_ms: u64,
) -> Result<Option<String>> {
    pre_spawn_with_workspace_and_turn(
        state_root,
        runtime_id,
        session_id,
        tool_input,
        RootHookContext::new(Some("/repo"), active_agents, now_ms),
    )
}

#[cfg(test)]
fn pre_spawn_with_workspace(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    hook_workspace_root: Option<&str>,
    active_agents: usize,
    now_ms: u64,
) -> Result<Option<String>> {
    pre_spawn_with_workspace_and_turn(
        state_root,
        runtime_id,
        session_id,
        tool_input,
        RootHookContext::new(hook_workspace_root, active_agents, now_ms),
    )
}

pub(crate) fn pre_spawn_with_workspace_and_turn(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    context: RootHookContext<'_>,
) -> Result<Option<String>> {
    let RootHookContext {
        workspace_root: hook_workspace_root,
        active_agents,
        now_ms,
        root_turn_id,
    } = context;
    let loaded_rules = rules::load_logged(state_root);
    let store = LedgerStore::open(state_root, session_id)?;
    let mut ledger = store
        .load(runtime_id, session_id, now_ms)?
        .unwrap_or_else(|| SessionLedger::new(runtime_id, session_id, now_ms));
    let mut prepared =
        match prepare_task_capsule(tool_input, hook_workspace_root, &loaded_rules.rules) {
            Ok(prepared) => prepared,
            Err(reason) => return Ok(Some(reason)),
        };
    prepared.trace.parent_id = root_turn_id.map(hash_component);
    if ledger.issued_task_ids.contains(&prepared.capsule.id) {
        return Ok(Some(duplicate_task_id_denial(
            &ledger,
            &prepared.capsule.id,
        )));
    }
    if let Some(reason) = ledger_capacity_denial(&ledger) {
        return Ok(Some(reason));
    }
    if let Some(reason) = concurrency_denial(&ledger, active_agents, now_ms) {
        return Ok(Some(reason));
    }
    let root_turn_id_hash = root_turn_id.map(hash_component);

    ledger.issued_task_ids.insert(prepared.capsule.id.clone());
    let trace = prepared.trace.clone();
    let task_id = prepared.capsule.id.clone();
    let role = prepared.role.clone();
    let fencing_token = ledger.next_fencing_token;
    ledger.next_fencing_token = ledger.next_fencing_token.saturating_add(1);
    let attempt_id = hash_component(&format!(
        "{}:{}:{}:{}",
        hash_component(runtime_id),
        hash_component(session_id),
        task_id,
        fencing_token
    ));
    let policy_revision = loaded_rules.rules.revision;
    let runtime_generation = ledger.runtime_generation;
    let origin_runtime_id_hash = ledger.runtime_id_hash.clone();
    ledger.reservations.insert(
        prepared.capsule.id.clone(),
        Reservation {
            task_id: prepared.capsule.id,
            runtime_generation,
            origin_runtime_id_hash,
            role: prepared.role,
            workspace_root: prepared.workspace_root,
            state: ReservationState::Pending,
            outcome: ExecutionOutcome::Unknown,
            agent_id_hash: None,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            trace_id: prepared.trace.trace_id,
            parent_id: prepared.trace.parent_id,
            capabilities: prepared.capabilities,
            started_at_ms: None,
            completed_at_ms: None,
            token_usage: None,
            error_message: None,
            attempt_id: attempt_id.clone(),
            fencing_token,
            policy_revision,
            fenced_at_ms: None,
            spawn_failed: false,
            pending_init_observed_at_ms: None,
            followup_count: 0,
            last_agent_id_hash: None,
            resume_requested_at_ms: None,
            interrupt_requested: false,
            root_turn_id_hash: root_turn_id_hash.clone(),
            current_turn_id_hash: None,
            retired_turn_id_hashes: BTreeSet::new(),
            usage_by_turn: BTreeMap::new(),
            current_turn_queued_at_ms: Some(now_ms),
            current_turn_started_at_ms: None,
        },
    );
    store.save(&mut ledger, now_ms)?;
    let mut event = SubagentTraceEvent::new(
        now_ms,
        &trace,
        TraceEventKind::Scheduled,
        ExecutionStatus::Pending,
        runtime_id,
        session_id,
        &task_id,
        None,
        Some(&role),
    );
    event.attributes.insert(
        "rules.source".into(),
        Value::String(format!("{:?}", loaded_rules.source).to_ascii_lowercase()),
    );
    event.attributes.insert(
        "rules.revision".into(),
        Value::Number(loaded_rules.rules.revision.into()),
    );
    event
        .attributes
        .insert("admission.mode".into(), Value::String("native".into()));
    event
        .attributes
        .insert("attempt.id".into(), Value::String(attempt_id.clone()));
    event
        .attributes
        .insert("fencing.token".into(), Value::Number(fencing_token.into()));
    event.attempt_hash = Some(hash_component(&attempt_id));
    event.root_turn_hash = root_turn_id_hash;
    TraceRecorder::new(state_root).record_best_effort(&event);
    Ok(None)
}

pub(crate) fn post_spawn(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    tool_response: Option<&Value>,
    now_ms: u64,
) -> Result<()> {
    let task_id = match spawn_task_id(tool_input) {
        Ok(Some(task_id)) => task_id,
        Ok(None) => return Ok(()),
        Err(()) => anyhow::bail!(
            "Codey spawn PostToolUse 门禁：task_name/taskName 别名冲突或类型无效，拒绝把回执关联到任何 reservation"
        ),
    };
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(());
    };
    let Some(reservation) = ledger.reservations.get(task_id) else {
        return Ok(());
    };
    if reservation.state != ReservationState::Pending {
        return Ok(());
    }
    let returned_agent_id =
        tool_response.and_then(|response| extract_spawn_binding_identifier(response, task_id));
    if let Some(agent_id) = returned_agent_id.as_deref() {
        let mut conflicts = identity_task_candidates(&ledger, agent_id);
        conflicts.remove(task_id);
        if !conflicts.is_empty() {
            conflicts.insert(task_id.to_string());
            let reason = format!(
                "spawn 回执 agent_id 与其他 attempt 冲突；关联任务：{}",
                conflicts.iter().cloned().collect::<Vec<_>>().join(", ")
            );
            fence_identity_conflict(&mut ledger, &conflicts, now_ms, &reason);
            store.save(&mut ledger, now_ms)?;
            anyhow::bail!(
                "{AGENT_ID_COLLISION_ERROR_CODE}: {reason}。所有相关活动 attempt 已被 fence，禁止复用该身份"
            );
        }
    }
    let reservation = ledger
        .reservations
        .get_mut(task_id)
        .expect("reservation checked above");
    let trace = reservation_trace(reservation);
    let role = reservation.role.clone();
    let mut trace_event = None;
    if returned_agent_id.is_none() && tool_response.is_some_and(response_is_explicit_failure) {
        reservation.state = ReservationState::Terminal;
        reservation.outcome = ExecutionOutcome::Failed;
        reservation.spawn_failed = true;
        reservation.pending_init_observed_at_ms = None;
        reservation.fenced_at_ms = Some(now_ms);
        reservation.updated_at_ms = now_ms;
        reservation.completed_at_ms = Some(now_ms);
        reservation.token_usage = None;
        reservation.error_message = Some("spawn tool reported failure".to_string());
        let mut event = SubagentTraceEvent::new(
            now_ms,
            &trace,
            TraceEventKind::Failed,
            ExecutionStatus::Failed,
            runtime_id,
            session_id,
            task_id,
            None,
            Some(&role),
        );
        event.latency_ms = Some(now_ms.saturating_sub(reservation.created_at_ms));
        event.usage = reservation.token_usage.clone();
        attach_duration_attributes(&mut event, reservation, now_ms);
        associate_trace_event(&mut event, reservation);
        event.error_code = Some("spawn_failed".into());
        event.error_message = reservation.error_message.clone();
        trace_event = Some(event);
    } else if let Some(agent_id) = returned_agent_id.as_deref() {
        reservation.state = ReservationState::Running;
        reservation.outcome = ExecutionOutcome::Unknown;
        reservation.pending_init_observed_at_ms = None;
        reservation.updated_at_ms = now_ms;
        reservation.started_at_ms = Some(now_ms);
        reservation.current_turn_started_at_ms = Some(now_ms);
        reservation.agent_id_hash = Some(hash_component(agent_id));
        let mut event = SubagentTraceEvent::new(
            now_ms,
            &trace,
            TraceEventKind::Started,
            ExecutionStatus::Running,
            runtime_id,
            session_id,
            task_id,
            Some(agent_id),
            Some(&role),
        );
        event.latency_ms = Some(now_ms.saturating_sub(reservation.created_at_ms));
        attach_duration_attributes(&mut event, reservation, now_ms);
        associate_trace_event(&mut event, reservation);
        trace_event = Some(event);
    } else {
        // 没有明确失败，也没有可绑定的代理 ID，只能确认工具调用已经返回，不能确认
        // 子代理是否真正创建。保留 Pending，等待生命周期事件或完整状态快照对账。
        reservation.updated_at_ms = now_ms;
    }
    let _ =
        rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms);
    store.save(&mut ledger, now_ms)?;
    if let Some(event) = trace_event {
        TraceRecorder::new(state_root).record_best_effort(&event);
    }
    Ok(())
}

/// Admission result for `agents.followup_task`.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum FollowupAdmission {
    Denied(String),
    /// The target is still running; the provider queues the task.
    Delivered,
    /// The target settled successfully; it reopens once the provider starts
    /// the new turn, so its earlier context is reused instead of respawning.
    ResumeRequested,
}

pub(crate) fn pre_followup_task(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    active_agents: usize,
    now_ms: u64,
    role_admission: impl FnOnce(&str) -> Result<Option<String>>,
) -> Result<FollowupAdmission> {
    let Some(target) = followup_task_target(tool_input) else {
        return Ok(FollowupAdmission::Denied(format!(
            "{FOLLOWUP_REQUIRES_ACTIVE_ATTEMPT_ERROR_CODE}: Codey 生命周期门禁：`agents.followup_task` 缺少非空 target，已在唤醒子代理前拒绝。不要重试本次调用；请修正目标，或由主代理接管。"
        )));
    };
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(FollowupAdmission::Denied(
            followup_without_active_attempt_denial(target, "当前会话没有可验证的委派账本"),
        ));
    };
    if rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms) {
        store.save(&mut ledger, now_ms)?;
    }
    let Some(task_id) = unique_task_for_identifier(&ledger, target)? else {
        return Ok(FollowupAdmission::Denied(
            followup_without_active_attempt_denial(
                target,
                "target 无法匹配当前账本中的 reservation",
            ),
        ));
    };
    let runtime_generation = ledger.runtime_generation;
    let reservation = ledger.reservations.get(&task_id).expect("resolved task");
    if reservation.state == ReservationState::Running
        && reservation.agent_id_hash.is_some()
        && reservation.fenced_at_ms.is_none()
        && !reservation.spawn_failed
    {
        if let Some(denial) = followup_limit_denial(reservation) {
            return Ok(FollowupAdmission::Denied(denial));
        }
        let reservation = ledger
            .reservations
            .get_mut(&task_id)
            .expect("resolved task");
        reservation.followup_count += 1;
        reservation.resume_requested_at_ms = Some(now_ms);
        reservation.updated_at_ms = now_ms;
        store.save(&mut ledger, now_ms)?;
        return Ok(FollowupAdmission::Delivered);
    }
    if reservation.state == ReservationState::Pending && reservation.fenced_at_ms.is_none() {
        return Ok(FollowupAdmission::Denied(format!(
            "{FOLLOWUP_REQUIRES_ACTIVE_ATTEMPT_ERROR_CODE}: Codey 生命周期门禁：目标 `{target}` 的 attempt `{}` 仍为 pending，尚未绑定 agent_id；已在唤醒子代理前拒绝。不要重试 `followup_task`，请先调用一次不带筛选的 `agents.list_agents` 对账并继续等待。若快照明确没有匹配代理，由主代理接管；只有范围实质改变且仍值得委派时，才使用全新的 task_name 调用 `agents.spawn_agent`。",
            reservation.attempt_id
        )));
    }
    if reservation.resumable(runtime_generation) {
        if reservation.resume_pending(now_ms) {
            return Ok(FollowupAdmission::Denied(format!(
                "{FOLLOWUP_REQUIRES_ACTIVE_ATTEMPT_ERROR_CODE}: 目标 `{target}` 的续派已在投递中；不要重复调用 `followup_task`，直接调用 `agents.wait_agent` 等待结果。"
            )));
        }
        if let Some(denial) = concurrency_denial(&ledger, active_agents, now_ms) {
            return Ok(FollowupAdmission::Denied(denial));
        }
        let role = ledger.reservations[&task_id].role.clone();
        if let Some(denial) = role_admission(&role)? {
            return Ok(FollowupAdmission::Denied(denial));
        }
        let reservation = ledger
            .reservations
            .get_mut(&task_id)
            .expect("resolved task");
        reservation.followup_count += 1;
        reservation.resume_requested_at_ms = Some(now_ms);
        reservation.updated_at_ms = now_ms;
        store.save(&mut ledger, now_ms)?;
        return Ok(FollowupAdmission::ResumeRequested);
    }
    if reservation.state == ReservationState::Terminal
        && reservation.outcome == ExecutionOutcome::Succeeded
        && let Some(denial) = followup_limit_denial(reservation)
    {
        return Ok(FollowupAdmission::Denied(denial));
    }
    Ok(FollowupAdmission::Denied(
        followup_without_active_attempt_denial(
            target,
            &format!(
                "匹配 attempt `{}` 不可续派（state={:?}, outcome={:?}）",
                reservation.attempt_id, reservation.state, reservation.outcome
            ),
        ),
    ))
}

fn followup_limit_denial(reservation: &Reservation) -> Option<String> {
    (reservation.followup_count >= MAX_FOLLOWUPS_PER_ATTEMPT).then(|| {
        format!(
            "{FOLLOWUP_REQUIRES_ACTIVE_ATTEMPT_ERROR_CODE}: attempt `{}` 已达到 follow-up 上限 {}；请由主代理接管，或使用新的 task_name 派发范围实质变化的任务。",
            reservation.attempt_id, MAX_FOLLOWUPS_PER_ATTEMPT
        )
    })
}

/// A successful followup call proves the provider accepted the task; reopen a
/// settled attempt now unless its own lifecycle events already did.
pub(crate) fn post_followup_task(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    tool_response: Option<&Value>,
    root_turn_id: Option<&str>,
    now_ms: u64,
) -> Result<()> {
    if tool_response.is_some_and(response_is_explicit_failure) {
        return Ok(());
    }
    let Some(target) = followup_task_target(tool_input) else {
        return Ok(());
    };
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(());
    };
    let rebound =
        rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms);
    let Some(task_id) = unique_task_for_identifier(&ledger, target)? else {
        if rebound {
            store.save(&mut ledger, now_ms)?;
        }
        return Ok(());
    };
    let (was_running, reopened) = {
        let reservation = ledger
            .reservations
            .get_mut(&task_id)
            .expect("resolved task");
        let was_running = reservation.state == ReservationState::Running;
        let reopened = reservation.resume_pending(now_ms);
        if reopened {
            reservation.reopen_for_followup(now_ms);
        }
        (was_running, reopened)
    };
    if reopened || rebound {
        store.save(&mut ledger, now_ms)?;
    }
    let reservation = ledger.reservations.get(&task_id).expect("resolved task");
    let trace = reservation_trace(reservation);
    let role = reservation.role.clone();
    let mut event = SubagentTraceEvent::new(
        now_ms,
        &trace,
        TraceEventKind::Resumed,
        if was_running || reservation.state.is_active() {
            ExecutionStatus::Running
        } else {
            ExecutionStatus::Pending
        },
        runtime_id,
        session_id,
        &task_id,
        Some(target),
        Some(&role),
    );
    associate_trace_event(&mut event, reservation);
    attach_duration_attributes(&mut event, reservation, now_ms);
    if let Some(root_turn_id) = root_turn_id {
        event.root_turn_hash = Some(hash_component(root_turn_id));
    }
    event
        .attributes
        .insert("followup.admitted".into(), Value::Bool(true));
    TraceRecorder::new(state_root).record_best_effort(&event);
    Ok(())
}

fn followup_without_active_attempt_denial(target: &str, detail: &str) -> String {
    format!(
        "{FOLLOWUP_REQUIRES_ACTIVE_ATTEMPT_ERROR_CODE}: Codey 生命周期门禁：`agents.followup_task` 只能用于当前会话中仍在运行的 attempt，或本次运行中已成功完成、未被中断且未达续派上限的 attempt；目标 `{target}` 不满足条件（{detail}），已在唤醒子代理前拒绝。不要重试 `followup_task`，也不要等待旧 canonical task 自行恢复。若仍有独立工作，使用全新的 task_name 调用 `agents.spawn_agent`；否则由主代理立即接管。"
    )
}

fn duplicate_task_id_denial(ledger: &SessionLedger, task_id: &str) -> String {
    let prefix = format!(
        "{DUPLICATE_TASK_ID_ERROR_CODE}: Codey 自适应委派门禁：任务 ID `{task_id}` 已在本轮编排账本中，禁止重复派生。"
    );
    match ledger.reservations.get(task_id) {
        Some(reservation) if reservation.state == ReservationState::Pending => format!(
            "{prefix} 账本状态为 `pending`，上次派生结果尚未确认。不要重发旧 ID，也不要把本次拒绝当作完成后立即 Stop；先调用一次不带筛选的 `agents.list_agents` 对账。若找到对应代理，等待其进入终态或消费已有终态结果；若明确没有匹配代理，默认由主代理接管。只有任务范围实质改变且仍值得委派时，才可用全新的 `task_name` 最多重试一次。禁止改走 `functions.exec` 重试派生。"
        ),
        Some(reservation) if reservation.state == ReservationState::Running => format!(
            "{prefix} 账本状态为 `running`，原派生已经建立。不要重发旧 ID，也不要直接 Stop；先调用一次不带筛选的 `agents.list_agents` 对账。若代理仍为 `running`、`pending_init` 或 `interrupted`，继续等待或必要协调；若已终态，消费已有结果；若快照明确没有匹配代理，由主代理接管。禁止改走 `functions.exec` 重试派生。"
        ),
        Some(reservation) if reservation.resumable(ledger.runtime_generation) => format!(
            "{prefix} 该子代理已成功完成且仍可续派。要在它的上下文上继续同一工作，调用 `agents.followup_task`（target 为 `{task_id}`）；与它无关的新任务请使用全新的 `task_name`。"
        ),
        Some(reservation) if reservation.spawn_failed => format!(
            "{prefix} 账本状态为 `failed`，上次派生已明确失败，成本点虽已退还但尝试次数仍计入。不要再次使用旧 ID，也不要把本次拒绝当作完成后立即 Stop；默认由主代理接管。只有任务范围实质改变且仍值得委派时，才可用全新的 `task_name` 最多重试一次。禁止改走 `functions.exec` 重试派生。"
        ),
        Some(reservation) => format!(
            "{prefix} 原任务已经进入终态或恢复态（outcome={:?}），不得重新派生；请消费已有结果并由根代理完成终局验收。",
            reservation.outcome
        ),
        None => format!(
            "{prefix} 当前无法从兼容账本恢复原 reservation。不要重发旧 ID，也不要立即 Stop；先调用一次不带筛选的 `agents.list_agents` 对账。若找到对应代理，等待或消费其结果；若明确没有匹配代理，默认由主代理接管。只有任务范围实质改变且仍值得委派时，才可用全新的 `task_name` 最多重试一次。"
        ),
    }
}

pub(crate) fn subagent_started_with_context(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    context: SubagentLifecycleContext<'_>,
    now_ms: u64,
) -> Result<bool> {
    update_reservation_lifecycle(
        state_root,
        runtime_id,
        session_id,
        context,
        ReservationState::Running,
        now_ms,
    )
}

#[cfg(test)]
pub(crate) fn subagent_stopped(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    agent_id: &str,
    now_ms: u64,
) -> Result<()> {
    subagent_stopped_with_context(
        state_root,
        runtime_id,
        session_id,
        SubagentLifecycleContext {
            agent_id,
            agent_type: None,
            transcript_path: None,
            turn_id: None,
        },
        now_ms,
    )
    .map(|_| ())
}

pub(crate) fn subagent_stopped_with_context(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    context: SubagentLifecycleContext<'_>,
    now_ms: u64,
) -> Result<bool> {
    update_reservation_lifecycle(
        state_root,
        runtime_id,
        session_id,
        context,
        ReservationState::Terminal,
        now_ms,
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AnonymousStopSettlement {
    pub(crate) agent_id_hash: Option<String>,
}

/// Settles an identity-less SubagentStop only when the ledger leaves exactly one
/// safe active candidate. Role information narrows the candidate set when the
/// Hook supplies it; ambiguity deliberately remains fail-closed for later
/// authoritative wait/list reconciliation.
pub(crate) fn settle_unique_anonymous_stop(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    agent_type: Option<&str>,
    now_ms: u64,
) -> Result<Option<AnonymousStopSettlement>> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(None);
    };
    let candidates = ledger
        .reservations
        .iter()
        .filter(|(_, reservation)| {
            reservation.state.is_active()
                && !reservation.followup_turn_is_unresolved()
                && agent_type.is_none_or(|role| reservation.role == role)
        })
        .map(|(task_id, _)| task_id.clone())
        .collect::<Vec<_>>();
    let [task_id] = candidates.as_slice() else {
        return Ok(None);
    };
    let reservation = ledger
        .reservations
        .get_mut(task_id)
        .expect("anonymous stop candidate must exist");
    let agent_id_hash = reservation
        .agent_id_hash
        .clone()
        .or_else(|| reservation.last_agent_id_hash.clone());
    if let Some(hash) = reservation.agent_id_hash.as_ref() {
        reservation.last_agent_id_hash = Some(hash.clone());
    }
    reservation.state = ReservationState::Terminal;
    reservation.outcome = ExecutionOutcome::Unknown;
    reservation.pending_init_observed_at_ms = None;
    reservation.updated_at_ms = now_ms;
    reservation.completed_at_ms = Some(now_ms);
    reservation.fenced_at_ms = Some(now_ms);
    reservation.error_message = None;
    store.save(&mut ledger, now_ms)?;
    Ok(Some(AnonymousStopSettlement { agent_id_hash }))
}

pub(crate) struct SubagentLifecycleContext<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) agent_type: Option<&'a str>,
    pub(crate) transcript_path: Option<&'a str>,
    pub(crate) turn_id: Option<&'a str>,
}

fn update_reservation_lifecycle(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    context: SubagentLifecycleContext<'_>,
    state: ReservationState,
    now_ms: u64,
) -> Result<bool> {
    let SubagentLifecycleContext {
        agent_id,
        agent_type,
        transcript_path,
        turn_id,
    } = context;
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        // Marker-only legacy sessions still need the gate fallback.
        return Ok(true);
    };
    let agent_hash = hash_component(agent_id);
    let mut candidates = identity_task_candidates(&ledger, agent_id);
    if candidates.is_empty()
        && let Some(task_id) = task_id_from_subagent_transcript(
            state_root,
            session_id,
            agent_id,
            agent_type,
            transcript_path,
            &ledger,
        )
    {
        candidates.insert(task_id);
    }
    if candidates.len() > 1 {
        let reason = format!(
            "生命周期标识 `{agent_id}` 同时指向多个 attempt：{}",
            candidates.iter().cloned().collect::<Vec<_>>().join(", ")
        );
        fence_identity_conflict(&mut ledger, &candidates, now_ms, &reason);
        store.save(&mut ledger, now_ms)?;
        anyhow::bail!("{AGENT_ID_COLLISION_ERROR_CODE}: {reason}");
    }
    let Some(task_id) = candidates.into_iter().next() else {
        // A provider-owned Start is still live work even when an older/newer
        // provider shape prevents reservation binding. Keep the marker barrier
        // until its matching Stop or an authoritative full snapshot arrives.
        return Ok(true);
    };
    if let Some(role) = agent_type
        && ledger
            .reservations
            .get(&task_id)
            .is_none_or(|reservation| reservation.role != role)
    {
        let reason = format!("生命周期事件角色 `{role}` 与 attempt `{task_id}` 的绑定角色不一致");
        fence_identity_conflict(
            &mut ledger,
            &BTreeSet::from([task_id.clone()]),
            now_ms,
            &reason,
        );
        store.save(&mut ledger, now_ms)?;
        anyhow::bail!("{AGENT_ID_COLLISION_ERROR_CODE}: {reason}");
    }
    if let Some(bound_hash) = ledger
        .reservations
        .get(&task_id)
        .and_then(|reservation| reservation.agent_id_hash.as_deref())
        && bound_hash != agent_hash
        && !is_provisional_task_binding(bound_hash, &task_id)
    {
        let reason = format!("生命周期 agent_id 与 attempt `{task_id}` 的既有运行时身份不一致");
        fence_identity_conflict(
            &mut ledger,
            &BTreeSet::from([task_id.clone()]),
            now_ms,
            &reason,
        );
        store.save(&mut ledger, now_ms)?;
        anyhow::bail!("{AGENT_ID_COLLISION_ERROR_CODE}: {reason}");
    }
    let mut trace_event = None;
    let mut lifecycle_turn_changed = false;
    if let Some(reservation) = ledger.reservations.get_mut(&task_id) {
        let turn_hash = turn_id.map(hash_component);
        let resumed = reservation.resume_requested_at_ms.is_some();
        if state == ReservationState::Running && reservation.resume_pending(now_ms) {
            reservation.reopen_for_followup(now_ms);
            lifecycle_turn_changed = true;
        }
        // 新轮可能在追派回执前直接完成；明确的新轮停止事件也能确认投递。
        if state == ReservationState::Terminal
            && reservation.resume_pending(now_ms)
            && turn_hash.as_deref().is_some_and(|turn| {
                reservation.current_turn_id_hash.as_deref() != Some(turn)
                    && !reservation.retired_turn_id_hashes.contains(turn)
            })
        {
            reservation.reopen_for_followup(now_ms);
            lifecycle_turn_changed = true;
        }
        if state == ReservationState::Running {
            if let Some(turn_hash) = turn_hash.as_deref() {
                if reservation.current_turn_id_hash.as_deref() != Some(turn_hash) {
                    if !reservation.bind_explicit_turn(turn_hash, now_ms) {
                        return Ok(false);
                    }
                    lifecycle_turn_changed = true;
                }
            } else if reservation.followup_turn_is_unresolved() {
                if !reservation.bind_anonymous_turn(now_ms) {
                    return Ok(false);
                }
                lifecycle_turn_changed = true;
            }
        } else if state == ReservationState::Terminal {
            if !reservation.accepts_terminal_turn(turn_hash.as_deref()) {
                return Ok(false);
            }
            if let Some(turn) = turn_hash.as_deref() {
                lifecycle_turn_changed |= reservation.bind_explicit_turn(turn, now_ms);
            }
        }
        if reservation.state == state {
            let should_track = if state == ReservationState::Terminal {
                !reservation.resume_pending(now_ms)
            } else {
                reservation.state.is_active()
            };
            let mut changed = lifecycle_turn_changed;
            if state == ReservationState::Terminal {
                if reservation
                    .agent_id_hash
                    .as_deref()
                    .is_some_and(|bound| is_provisional_task_binding(bound, &task_id))
                {
                    reservation.agent_id_hash = Some(agent_hash.clone());
                    changed = true;
                }
                if reservation.last_agent_id_hash.as_deref() != Some(agent_hash.as_str()) {
                    reservation.last_agent_id_hash = Some(agent_hash);
                    changed = true;
                }
            } else if reservation.agent_id_hash.as_deref() != Some(agent_hash.as_str()) {
                reservation.agent_id_hash = Some(agent_hash);
                if state == ReservationState::Running {
                    reservation.started_at_ms.get_or_insert(now_ms);
                }
                changed = true;
            }
            if reservation.pending_init_observed_at_ms.take().is_some() {
                changed = true;
            }
            if changed {
                reservation.updated_at_ms = now_ms;
                store.save(&mut ledger, now_ms)?;
            }
            return Ok(should_track);
        }
        if reservation.state.transition_to(state).is_none() {
            return Ok(state == ReservationState::Terminal
                && !reservation.state.is_active()
                && !reservation.resume_pending(now_ms));
        }
        reservation.state = state;
        reservation.agent_id_hash = Some(agent_hash.clone());
        if state == ReservationState::Terminal {
            reservation.last_agent_id_hash = Some(agent_hash);
        }
        reservation.pending_init_observed_at_ms = None;
        reservation.updated_at_ms = now_ms;
        let trace_status = match state {
            ReservationState::Running => {
                reservation.outcome = ExecutionOutcome::Unknown;
                reservation.started_at_ms.get_or_insert(now_ms);
                reservation.current_turn_started_at_ms.get_or_insert(now_ms);
                Some((
                    if resumed {
                        TraceEventKind::Resumed
                    } else {
                        TraceEventKind::Started
                    },
                    ExecutionStatus::Running,
                ))
            }
            ReservationState::Terminal => {
                reservation.outcome = ExecutionOutcome::Unknown;
                reservation.completed_at_ms = Some(now_ms);
                reservation.fenced_at_ms = Some(now_ms);
                reservation.error_message = None;
                // SubagentStop proves only that execution ended. Emitting a
                // failed trace here would double-count the attempt when the
                // subsequent wait/list response supplies its real outcome.
                None
            }
            ReservationState::Recovered => {
                reservation.outcome = ExecutionOutcome::Lost;
                reservation.completed_at_ms = Some(now_ms);
                reservation.fenced_at_ms = Some(now_ms);
                Some((TraceEventKind::Recovered, ExecutionStatus::Recovered))
            }
            ReservationState::Pending => {
                Some((TraceEventKind::Scheduled, ExecutionStatus::Pending))
            }
        };
        if let Some((event_kind, status)) = trace_status {
            let trace = reservation_trace(reservation);
            let mut event = SubagentTraceEvent::new(
                now_ms,
                &trace,
                event_kind,
                status,
                runtime_id,
                session_id,
                &task_id,
                Some(agent_id),
                Some(&reservation.role),
            );
            event.latency_ms = Some(now_ms.saturating_sub(reservation.created_at_ms));
            event.usage = reservation.token_usage.clone();
            attach_duration_attributes(&mut event, reservation, now_ms);
            associate_trace_event(&mut event, reservation);
            if resumed {
                event
                    .attributes
                    .insert("resume.source".into(), Value::String("lifecycle".into()));
            }
            event.attributes.insert(
                "execution.outcome".into(),
                Value::String(format!("{:?}", reservation.outcome).to_ascii_lowercase()),
            );
            trace_event = Some(event);
        }
    }
    store.save(&mut ledger, now_ms)?;
    if let Some(event) = trace_event {
        TraceRecorder::new(state_root).record_best_effort(&event);
    }
    Ok(true)
}

#[derive(Clone, Copy)]
pub(crate) enum StatusResponseSource {
    /// 等待队列可能带来尚未消费的历史通知。
    Notification,
    /// 当前状态查询；参数表示调用方已确认所有代理都已结束。
    Snapshot(bool),
}

#[derive(Default)]
pub(crate) struct StatusResponseObservation {
    pub settled_agent_hashes: Vec<String>,
    pub needs_snapshot: bool,
}

pub(crate) fn observe_status_response(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_response: Option<&Value>,
    source: StatusResponseSource,
    now_ms: u64,
) -> Result<StatusResponseObservation> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(StatusResponseObservation::default());
    };
    let rebound =
        rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms);
    let mut terminal_tasks = BTreeMap::<String, TerminalTaskObservation>::new();
    let mut usage_by_task_turn = BTreeMap::new();
    let mut needs_snapshot = false;
    if let Some(response) = tool_response {
        match collect_terminal_task_outcomes(
            response,
            &mut ledger,
            &mut terminal_tasks,
            &mut usage_by_task_turn,
            source,
            now_ms,
        ) {
            Ok(ignored_unscoped) => needs_snapshot = ignored_unscoped,
            Err(error) => {
                store.save(&mut ledger, now_ms)?;
                return Err(error);
            }
        }
    }
    let mut status_usage = Vec::new();
    if let Some(response) = tool_response {
        crate::subagent::protocol::collect_native_status_usage_observations(
            response,
            &mut status_usage,
        );
    }
    for observation in status_usage {
        let Ok(Some(task_id)) = unique_task_for_identifier(&ledger, &observation.identifier) else {
            continue;
        };
        let observed_usage = observation.usage;
        usage_by_task_turn
            .entry(task_id)
            .or_default()
            .entry(hash_component(&observation.turn_id))
            .and_modify(|current| {
                *current = merge_cumulative_usage(current, observed_usage.clone());
            })
            .or_insert(observed_usage);
    }
    // Usage can arrive in a live status entry before the terminal snapshot.
    // Persist it independently so a later completion does not need to copy a
    // batch total or infer which child owns it.
    let mut usage_only_changed = false;
    for (task_id, observations) in &usage_by_task_turn {
        let Some(reservation) = ledger.reservations.get_mut(task_id) else {
            continue;
        };
        for (turn_hash, usage) in observations {
            let current_turn = reservation.current_turn_id_hash.as_deref();
            let same_current_turn = current_turn == Some(turn_hash.as_str());
            let terminal_refinement = reservation.state == ReservationState::Terminal
                && reservation.outcome == ExecutionOutcome::Unknown
                && terminal_tasks.get(task_id).is_some_and(|observation| {
                    observation
                        .turn_hash
                        .as_deref()
                        .is_none_or(|turn| turn == turn_hash)
                });
            let unresolved_followup = reservation.followup_turn_is_unresolved();
            let retired_turn = reservation.retired_turn_id_hashes.contains(turn_hash);
            let frozen_history = retired_turn
                || (!unresolved_followup
                    && current_turn.is_some_and(|current| current != turn_hash))
                || (same_current_turn
                    && reservation.state == ReservationState::Terminal
                    && !terminal_refinement);
            let full_usage_refresh =
                observations.len() == 1 && !frozen_history && !same_current_turn;
            let observed_usage = usage.clone();
            let cumulative_usage = reservation.usage_by_turn.get(turn_hash).map_or_else(
                || observed_usage.clone(),
                |current| merge_cumulative_usage(current, observed_usage.clone()),
            );
            if !frozen_history
                && reservation.usage_by_turn.get(turn_hash) != Some(&cumulative_usage)
            {
                reservation
                    .usage_by_turn
                    .insert(turn_hash.clone(), cumulative_usage.clone());
                usage_only_changed = true;
            }
            let trusted_current_turn = same_current_turn
                && (reservation.state.is_active() || terminal_refinement)
                && !frozen_history;
            if trusted_current_turn {
                if reservation.token_usage.as_ref() != Some(&cumulative_usage) {
                    reservation.token_usage = Some(cumulative_usage);
                    usage_only_changed = true;
                }
            } else if full_usage_refresh && reservation.bind_explicit_turn(turn_hash, now_ms) {
                usage_only_changed = true;
            }
        }
    }
    if matches!(source, StatusResponseSource::Snapshot(true)) {
        for (task_id, reservation) in &ledger.reservations {
            if reservation.state.is_active() && !reservation.followup_turn_is_unresolved() {
                terminal_tasks
                    .entry(task_id.clone())
                    .or_insert(TerminalTaskObservation {
                        outcome: ExecutionOutcome::Lost,
                        turn_hash: None,
                    });
            }
        }
    }
    let mut changed = false;
    let mut agent_id_hashes = Vec::new();
    let mut trace_events = Vec::new();
    for (task_id, observation) in terminal_tasks {
        let outcome = observation.outcome;
        let Some(reservation) = ledger.reservations.get_mut(&task_id) else {
            continue;
        };
        if reservation.followup_turn_is_unresolved() {
            let bound = match observation.turn_hash.as_deref() {
                Some(turn) => reservation.bind_explicit_turn(turn, now_ms),
                None if matches!(source, StatusResponseSource::Snapshot(_)) => {
                    reservation.bind_anonymous_turn(now_ms)
                }
                None => false,
            };
            if !bound {
                continue;
            }
        }
        if reservation.current_turn_id_hash.is_none()
            && let Some(turn_hash) = observation.turn_hash.as_deref()
            && !reservation.bind_explicit_turn(turn_hash, now_ms)
        {
            continue;
        }
        let transitions_to_terminal = reservation.state != ReservationState::Terminal
            && reservation
                .state
                .transition_to(ReservationState::Terminal)
                .is_some();
        let refines_lifecycle_stop = reservation.state == ReservationState::Terminal
            && reservation.outcome == ExecutionOutcome::Unknown;
        if transitions_to_terminal || refines_lifecycle_stop {
            if let Some(agent_id_hash) = reservation.agent_id_hash.take() {
                reservation.last_agent_id_hash = Some(agent_id_hash.clone());
                agent_id_hashes.push(agent_id_hash);
            } else if let Some(last_hash) = reservation.last_agent_id_hash.clone() {
                agent_id_hashes.push(last_hash);
            }
            reservation.state = ReservationState::Terminal;
            reservation.outcome = outcome;
            reservation.fenced_at_ms.get_or_insert(now_ms);
            reservation.pending_init_observed_at_ms = None;
            reservation.updated_at_ms = now_ms;
            reservation.completed_at_ms.get_or_insert(now_ms);
            reservation.error_message = match outcome {
                ExecutionOutcome::Succeeded => None,
                ExecutionOutcome::Failed => {
                    Some("authoritative agent status reported failure".into())
                }
                ExecutionOutcome::TimedOut => Some("authoritative agent status timed out".into()),
                ExecutionOutcome::Lost => Some(
                    "authoritative status snapshot settled the attempt without a successful result"
                        .into(),
                ),
                ExecutionOutcome::Unknown => Some("terminal outcome was not recognized".into()),
            };
            let trace = reservation_trace(reservation);
            let success = outcome.is_success();
            let mut event = SubagentTraceEvent::new(
                now_ms,
                &trace,
                if success {
                    TraceEventKind::Completed
                } else {
                    TraceEventKind::Failed
                },
                if success {
                    ExecutionStatus::Succeeded
                } else {
                    ExecutionStatus::Failed
                },
                runtime_id,
                session_id,
                &task_id,
                None,
                Some(&reservation.role),
            );
            event.latency_ms = Some(now_ms.saturating_sub(reservation.created_at_ms));
            event.usage = reservation.token_usage.clone();
            attach_duration_attributes(&mut event, reservation, now_ms);
            associate_trace_event(&mut event, reservation);
            event.attributes.insert(
                "execution.outcome".into(),
                Value::String(format!("{outcome:?}").to_ascii_lowercase()),
            );
            if !success {
                event.error_code = Some(outcome.failure_error_code().into());
                event.error_message = reservation.error_message.clone();
            }
            trace_events.push(event);
            changed = true;
        }
    }
    if changed || usage_only_changed || rebound {
        store.save(&mut ledger, now_ms)?;
    }
    if changed {
        let recorder = TraceRecorder::new(state_root);
        for event in &trace_events {
            recorder.record_best_effort(event);
        }
    }
    agent_id_hashes.sort();
    agent_id_hashes.dedup();
    Ok(StatusResponseObservation {
        settled_agent_hashes: agent_id_hashes,
        needs_snapshot,
    })
}

/// Reconciles a full provider list snapshot into reservation-local PendingInit
/// observations and recovers only the attempts whose own grace period elapsed.
/// A live sibling never clears or restarts another reservation's timer.
pub(crate) fn reconcile_pending_init_status_response(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_response: Option<&Value>,
    now_ms: u64,
    grace_ms: u64,
) -> Result<Option<Vec<String>>> {
    let mut observations = Vec::new();
    if let Some(response) = tool_response {
        crate::subagent::protocol::collect_agent_status_observations(response, &mut observations);
    }
    reconcile_pending_init_observations(
        state_root,
        runtime_id,
        session_id,
        &observations,
        now_ms,
        grace_ms,
    )
}

/// Sweeps persisted reservation-local PendingInit timers without requiring a
/// fresh provider response. Stop uses this so a timer cannot be extended merely
/// because another child remains live or the provider stops returning updates.
pub(crate) fn recover_expired_pending_init_reservations(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
    grace_ms: u64,
) -> Result<Option<Vec<String>>> {
    reconcile_pending_init_observations(state_root, runtime_id, session_id, &[], now_ms, grace_ms)
}

fn reconcile_pending_init_observations(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    observations: &[crate::subagent::protocol::AgentStatusObservation],
    now_ms: u64,
    grace_ms: u64,
) -> Result<Option<Vec<String>>> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(None);
    };
    let mut changed =
        rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms);

    let mut task_states = BTreeMap::<String, AgentState>::new();
    let mut conflicting_states = BTreeSet::new();
    for observation in observations {
        let mut resolved_tasks = BTreeSet::new();
        for identifier in &observation.identifiers {
            let candidates = identity_task_candidates(&ledger, identifier);
            if candidates.len() > 1 {
                let reason = format!(
                    "PendingInit 状态标识 `{identifier}` 同时指向多个 attempt（{}）",
                    candidates.iter().cloned().collect::<Vec<_>>().join(", ")
                );
                fence_identity_conflict(&mut ledger, &candidates, now_ms, &reason);
                store.save(&mut ledger, now_ms)?;
                anyhow::bail!("{AGENT_ID_COLLISION_ERROR_CODE}: {reason}");
            }
            resolved_tasks.extend(candidates);
        }
        if resolved_tasks.len() > 1 {
            let reason = format!(
                "同一 PendingInit 状态条目的身份指向不同 attempt（{}）",
                resolved_tasks
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            fence_identity_conflict(&mut ledger, &resolved_tasks, now_ms, &reason);
            store.save(&mut ledger, now_ms)?;
            anyhow::bail!("{AGENT_ID_COLLISION_ERROR_CODE}: {reason}");
        }
        let Some(task_id) = resolved_tasks.into_iter().next() else {
            continue;
        };
        if task_states
            .get(&task_id)
            .is_some_and(|current| *current != observation.state)
        {
            task_states.remove(&task_id);
            conflicting_states.insert(task_id);
            continue;
        }
        if !conflicting_states.contains(&task_id) {
            task_states.insert(task_id, observation.state);
        }
    }

    for (task_id, state) in task_states {
        let Some(reservation) = ledger.reservations.get_mut(&task_id) else {
            continue;
        };
        let next_observed_at = if reservation.state.is_active() && state == AgentState::PendingInit
        {
            Some(reservation.pending_init_observed_at_ms.unwrap_or(now_ms))
        } else {
            None
        };
        if reservation.pending_init_observed_at_ms != next_observed_at {
            reservation.pending_init_observed_at_ms = next_observed_at;
            reservation.updated_at_ms = now_ms;
            changed = true;
        }
    }

    let mut agent_id_hashes = Vec::new();
    let mut trace_events = Vec::new();
    for (task_id, reservation) in &mut ledger.reservations {
        if !reservation.state.is_active() {
            if reservation.pending_init_observed_at_ms.take().is_some() {
                changed = true;
            }
            continue;
        }
        let Some(observed_at_ms) = reservation.pending_init_observed_at_ms else {
            continue;
        };
        if now_ms.saturating_sub(observed_at_ms) < grace_ms {
            continue;
        }

        let trace = reservation_trace(reservation);
        let role = reservation.role.clone();
        if let Some(agent_id_hash) = reservation.agent_id_hash.take() {
            reservation.last_agent_id_hash = Some(agent_id_hash.clone());
            agent_id_hashes.push(agent_id_hash);
        } else if let Some(last_hash) = reservation.last_agent_id_hash.clone() {
            agent_id_hashes.push(last_hash);
        }
        reservation.state = ReservationState::Recovered;
        reservation.outcome = ExecutionOutcome::Lost;
        reservation.pending_init_observed_at_ms = None;
        reservation.updated_at_ms = now_ms;
        reservation.completed_at_ms = Some(now_ms);
        reservation.fenced_at_ms = Some(now_ms);
        reservation.error_message = Some(format!(
            "provider kept this attempt in pending_init for at least {grace_ms} ms"
        ));

        let mut event = SubagentTraceEvent::new(
            now_ms,
            &trace,
            TraceEventKind::Recovered,
            ExecutionStatus::Recovered,
            runtime_id,
            session_id,
            task_id,
            None,
            Some(&role),
        );
        event.latency_ms = Some(now_ms.saturating_sub(reservation.created_at_ms));
        event.error_code = Some("pending_init_grace_elapsed".into());
        event.error_message = reservation.error_message.clone();
        event
            .attributes
            .insert("execution.outcome".into(), Value::String("lost".into()));
        event.attributes.insert(
            "pending_init.observed_at_ms".into(),
            Value::Number(observed_at_ms.into()),
        );
        event.attributes.insert(
            "pending_init.elapsed_ms".into(),
            Value::Number(now_ms.saturating_sub(observed_at_ms).into()),
        );
        event.latency_ms = Some(now_ms.saturating_sub(reservation.created_at_ms));
        attach_duration_attributes(&mut event, reservation, now_ms);
        associate_trace_event(&mut event, reservation);
        trace_events.push(event);
        changed = true;
    }

    if changed {
        store.save(&mut ledger, now_ms)?;
        let recorder = TraceRecorder::new(state_root);
        for event in &trace_events {
            recorder.record_best_effort(event);
        }
    }
    Ok(Some(agent_id_hashes))
}

/// Returns the lifecycle ledger projection when a session ledger exists.
/// Active-marker files remain a migration fallback in the gate, but they are
/// no longer the primary source of truth for newly scheduled work.
pub(crate) fn active_reservation_count(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
) -> Result<Option<usize>> {
    Ok(
        active_reservation_projection(state_root, runtime_id, session_id, now_ms)?
            .map(|(count, _, _)| count),
    )
}

/// A single-target status reply may only update that target, even if a provider
/// accidentally returns another child's identity or a multi-agent envelope.
pub(crate) fn single_agent_status_matches_target(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    tool_response: Option<&Value>,
    now_ms: u64,
) -> Result<bool> {
    let (Some(target), Some(response)) = (interrupt_task_target(tool_input), tool_response) else {
        return Ok(false);
    };
    let mut observations = Vec::new();
    crate::subagent::protocol::collect_agent_status_observations(response, &mut observations);
    let mut terminal = Vec::new();
    crate::subagent::protocol::collect_terminal_observations(response, &mut terminal);
    let identifiers = observations
        .iter()
        .flat_map(|observation| observation.identifiers.iter())
        .chain(terminal.iter().map(|observation| &observation.identifier))
        .collect::<Vec<_>>();
    if identifiers.is_empty() {
        return Ok(false);
    }
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(identifiers
            .iter()
            .all(|identifier| identifier.as_str() == target));
    };
    if rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms) {
        store.save(&mut ledger, now_ms)?;
    }
    let expected = identity_task_candidates(&ledger, &target);
    Ok(expected.len() == 1
        && identifiers
            .iter()
            .all(|identifier| identity_task_candidates(&ledger, identifier) == expected))
}

/// Task names of the attempts the ledger still considers active, used to keep
/// gate continuations short. `None` means a marker-only session has no ledger.
pub(crate) fn active_task_names(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
) -> Result<Option<Vec<String>>> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(None);
    };
    Ok(Some(
        ledger
            .reservations
            .iter()
            .filter(|(_, reservation)| reservation.state.is_active())
            .map(|(task_id, _)| task_id.clone())
            .collect(),
    ))
}

type ActiveReservationProjection = (usize, BTreeSet<String>, BTreeSet<String>);

pub(crate) fn active_reservation_projection(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
) -> Result<Option<ActiveReservationProjection>> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(None);
    };
    if rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms) {
        store.save(&mut ledger, now_ms)?;
    }
    let active = ledger
        .reservations
        .values()
        .filter(|reservation| reservation.state.is_active())
        .collect::<Vec<_>>();
    let identities: BTreeSet<String> = active
        .iter()
        .filter_map(|reservation| reservation.agent_id_hash.clone())
        .collect();
    let settled_identities = ledger
        .reservations
        .values()
        .filter(|reservation| !reservation.state.is_active())
        .flat_map(|reservation| {
            reservation
                .agent_id_hash
                .iter()
                .chain(reservation.last_agent_id_hash.iter())
                .cloned()
        })
        .filter(|hash| !identities.contains(hash))
        .collect();
    Ok(Some((active.len(), identities, settled_identities)))
}

/// Whether the root may keep writing and running commands: every active
/// attempt is bound, declares no file writes, and no legacy marker belongs to
/// an attempt the ledger does not know.
pub(crate) fn active_attempts_are_read_only(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    marker_hashes: &BTreeSet<String>,
    now_ms: u64,
) -> Result<bool> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(false);
    };
    if rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms) {
        store.save(&mut ledger, now_ms)?;
    }
    let active = ledger
        .reservations
        .values()
        .filter(|reservation| reservation.state.is_active())
        .collect::<Vec<_>>();
    let bound = active
        .iter()
        .filter_map(|reservation| reservation.agent_id_hash.as_deref())
        .collect::<BTreeSet<_>>();
    let settled = ledger
        .reservations
        .values()
        .filter(|reservation| !reservation.state.is_active())
        .flat_map(|reservation| {
            reservation
                .agent_id_hash
                .as_deref()
                .into_iter()
                .chain(reservation.last_agent_id_hash.as_deref())
        })
        .filter(|hash| !bound.contains(*hash))
        .collect::<BTreeSet<_>>();
    let live_marker_hashes = marker_hashes
        .iter()
        .filter(|hash| !settled.contains(hash.as_str()))
        .collect::<Vec<_>>();
    Ok(!active.is_empty()
        && active.iter().all(|reservation| {
            reservation.agent_id_hash.is_some()
                && reservation.fenced_at_ms.is_none()
                && reservation.state.is_active()
                && reservation.role == crate::config::SUBAGENT_ROLE_EXPLORER
        })
        && live_marker_hashes
            .iter()
            .all(|hash| bound.contains(hash.as_str()))
        && !bound.is_empty()
        && bound.iter().all(|hash| marker_hashes.contains(*hash)))
}

/// Atomically fences every still-active reservation before the gate discards
/// legacy marker files. This keeps the ledger as the authoritative source of
/// truth and prevents a Stop recovery loop from resurrecting stale work.
pub(crate) fn recover_active_reservations(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    reason: &str,
    now_ms: u64,
) -> Result<usize> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(0);
    };
    let mut recovered = 0_usize;
    for reservation in ledger.reservations.values_mut() {
        if !reservation.state.is_active() {
            continue;
        }
        reservation.state = ReservationState::Recovered;
        reservation.outcome = ExecutionOutcome::Lost;
        if let Some(agent_id_hash) = reservation.agent_id_hash.take() {
            reservation.last_agent_id_hash = Some(agent_id_hash);
        }
        reservation.pending_init_observed_at_ms = None;
        reservation.updated_at_ms = now_ms;
        reservation.completed_at_ms = Some(now_ms);
        reservation.fenced_at_ms = Some(now_ms);
        reservation.error_message = Some(reason.to_string());
        recovered = recovered.saturating_add(1);
    }
    if recovered > 0 {
        store.save(&mut ledger, now_ms)?;
    }
    Ok(recovered)
}

/// Called only after the gate's corruption grace expires. A damaged marker
/// must also fence a healthy ledger; an unreadable ledger is kept for diagnosis.
pub(crate) fn recover_corrupt_gate_state(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
) -> Result<()> {
    let store = LedgerStore::open(state_root, session_id)?;
    if let Some(bytes) = store.read_bytes()? {
        let corrupt = match serde_json::from_slice::<SessionLedger>(&bytes) {
            Ok(mut ledger) => {
                anyhow::ensure!(
                    !ledger
                        .retired_runtime_id_hashes
                        .contains(&hash_component(runtime_id)),
                    "{STALE_RUNTIME_ERROR_CODE}: 已退役 runtime 不得回收当前账本"
                );
                ledger.session_id_hash != hash_component(session_id)
                    || !(MIN_LEDGER_SCHEMA_VERSION..=LEDGER_SCHEMA_VERSION)
                        .contains(&ledger.schema_version)
                    || validate_ledger(&mut ledger).is_err()
                    || validate_unique_agent_bindings(&ledger).is_err()
            }
            Err(_) => true,
        };
        if corrupt {
            return store.quarantine_corrupt_ledger(&bytes, "门禁状态持续损坏且恢复等待期已结束");
        }
    }
    drop(store);
    recover_active_reservations(
        state_root,
        runtime_id,
        session_id,
        "gate state remained corrupt beyond recovery grace",
        now_ms,
    )?;
    Ok(())
}

/// A full provider snapshot with no children is authoritative for a spawn that
/// never produced a binding or lifecycle start. Running/bound attempts remain
/// untouched because an empty snapshot may still be transient for live agents.
pub(crate) fn recover_unstarted_reservations(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
) -> Result<usize> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(0);
    };
    let mut recovered = 0_usize;
    for reservation in ledger.reservations.values_mut() {
        if reservation.state != ReservationState::Pending
            || reservation.agent_id_hash.is_some()
            || reservation.started_at_ms.is_some()
        {
            continue;
        }
        reservation.state = ReservationState::Recovered;
        reservation.outcome = ExecutionOutcome::Lost;
        reservation.pending_init_observed_at_ms = None;
        reservation.updated_at_ms = now_ms;
        reservation.completed_at_ms = Some(now_ms);
        reservation.fenced_at_ms = Some(now_ms);
        reservation.error_message =
            Some("full agent list reported no child for the pending spawn".into());
        recovered = recovered.saturating_add(1);
    }
    if recovered > 0 {
        store.save(&mut ledger, now_ms)?;
    }
    Ok(recovered)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InterruptSettlement {
    /// Hash used by the legacy active-marker filename. The ledger remains the
    /// source of truth, but returning it lets the gate remove the migration
    /// fallback without retaining a raw provider identifier.
    pub(crate) agent_id_hash: Option<String>,
}

/// Revoke tool access before invoking the provider: interrupting a turn can
/// immediately start an already queued followup. Keep the reservation active
/// (and its writer lock held) until an acknowledgement or terminal observation
/// arrives. A failed interrupt must not silently restore the revoked access.
pub(crate) fn pre_interrupt_agent(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    now_ms: u64,
) -> Result<()> {
    let Some(target) = interrupt_task_target(tool_input) else {
        return Ok(());
    };
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(());
    };
    let mut changed =
        rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms);
    let Some(task_id) = unique_task_for_identifier(&ledger, &target)? else {
        if changed {
            store.save(&mut ledger, now_ms)?;
        }
        return Ok(());
    };
    let reservation = ledger
        .reservations
        .get_mut(&task_id)
        .expect("resolved task");
    changed |= !reservation.interrupt_requested;
    reservation.interrupt_requested = true;
    reservation.resume_requested_at_ms = None;
    if reservation.state.is_active() && reservation.fenced_at_ms.is_none() {
        reservation.fenced_at_ms = Some(now_ms);
        reservation.error_message =
            Some("root requested interrupt; tool access revoked pending settlement".into());
        changed = true;
    }
    if changed {
        reservation.updated_at_ms = now_ms;
        store.save(&mut ledger, now_ms)?;
    }
    Ok(())
}

/// Applies a provider-owned interrupt acknowledgement only after every identity
/// in that acknowledgement resolves to the exact reservation requested by the
/// root. A live/pending acknowledgement means the root abandoned the task; a
/// target-specific prior terminal outcome instead settles the attempt with that
/// authoritative result. The provider queue may still start another turn, so
/// retain the identity binding to deny its tools and reject late lifecycle starts.
pub(crate) fn settle_interrupt_acknowledgement(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    tool_input: Option<&Value>,
    acknowledgement: &InterruptAcknowledgement,
    now_ms: u64,
) -> Result<Option<InterruptSettlement>> {
    let Some(target) = interrupt_task_target(tool_input) else {
        return Ok(None);
    };
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(mut ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(None);
    };
    let rebound =
        rebind_provisional_reservations_from_sessions(state_root, session_id, &mut ledger, now_ms);
    let Some(task_id) = unique_task_for_identifier(&ledger, &target)? else {
        if rebound {
            store.save(&mut ledger, now_ms)?;
        }
        return Ok(None);
    };

    // Missing response identities remain backward compatible. Once the
    // provider supplies one, however, it is authoritative enough that an
    // unknown, ambiguous, or mismatched identity must keep the fence intact.
    for identifier in &acknowledgement.identifiers {
        let Ok(Some(identity_task_id)) = unique_task_for_identifier(&ledger, identifier) else {
            if rebound {
                store.save(&mut ledger, now_ms)?;
            }
            return Ok(None);
        };
        if identity_task_id != task_id {
            if rebound {
                store.save(&mut ledger, now_ms)?;
            }
            return Ok(None);
        }
    }

    let reservation = ledger
        .reservations
        .get_mut(&task_id)
        .expect("resolved reservation must exist");
    let agent_id_hash = reservation
        .agent_id_hash
        .clone()
        .or_else(|| reservation.last_agent_id_hash.clone());
    if let Some(hash) = reservation.agent_id_hash.as_ref() {
        reservation.last_agent_id_hash = Some(hash.clone());
    }
    let refines_unknown_terminal = reservation.state == ReservationState::Terminal
        && reservation.outcome == ExecutionOutcome::Unknown
        && acknowledgement.prior_outcome.is_some();
    if !reservation.state.is_active() && !refines_unknown_terminal {
        if rebound {
            store.save(&mut ledger, now_ms)?;
        }
        return Ok(Some(InterruptSettlement { agent_id_hash }));
    }

    let trace = reservation_trace(reservation);
    let role = reservation.role.clone();
    let prior_outcome = acknowledgement.prior_outcome.map(ExecutionOutcome::from);
    let outcome = prior_outcome.unwrap_or(ExecutionOutcome::Lost);
    reservation.state = if prior_outcome.is_some() {
        ReservationState::Terminal
    } else {
        ReservationState::Recovered
    };
    reservation.outcome = outcome;
    // Retain the binding as a tombstone for queued turns using an opaque id.
    reservation.pending_init_observed_at_ms = None;
    reservation.updated_at_ms = now_ms;
    reservation.completed_at_ms = Some(now_ms);
    reservation.fenced_at_ms = Some(now_ms);
    reservation.error_message = match prior_outcome {
        Some(ExecutionOutcome::Succeeded) => None,
        Some(ExecutionOutcome::Failed) => {
            Some("interrupt acknowledgement reported that the task had already failed".into())
        }
        Some(ExecutionOutcome::TimedOut) => {
            Some("interrupt acknowledgement reported that the task had already timed out".into())
        }
        Some(ExecutionOutcome::Lost) => Some(
            "interrupt acknowledgement reported that the task had already become unavailable"
                .into(),
        ),
        Some(ExecutionOutcome::Unknown) => unreachable!(),
        None => {
            Some("root successfully interrupted and permanently abandoned this task".to_string())
        }
    };
    let error_message = reservation.error_message.clone();
    let reservation_snapshot = (
        reservation.attempt_id.clone(),
        reservation.root_turn_id_hash.clone(),
        reservation.current_turn_id_hash.clone(),
        reservation.created_at_ms,
        reservation.current_turn_queued_at_ms,
        reservation.current_turn_started_at_ms,
        reservation.started_at_ms,
    );
    store.save(&mut ledger, now_ms)?;

    let success = outcome.is_success();
    let mut event = if prior_outcome.is_some() {
        SubagentTraceEvent::new(
            now_ms,
            &trace,
            if success {
                TraceEventKind::Completed
            } else {
                TraceEventKind::Failed
            },
            if success {
                ExecutionStatus::Succeeded
            } else {
                ExecutionStatus::Failed
            },
            runtime_id,
            session_id,
            &task_id,
            Some(&target),
            Some(&role),
        )
    } else {
        SubagentTraceEvent::new(
            now_ms,
            &trace,
            TraceEventKind::Recovered,
            ExecutionStatus::Recovered,
            runtime_id,
            session_id,
            &task_id,
            Some(&target),
            Some(&role),
        )
    };
    event.attributes.insert(
        "execution.outcome".into(),
        Value::String(format!("{outcome:?}").to_ascii_lowercase()),
    );
    let (
        attempt_id,
        root_turn_hash,
        turn_hash,
        created_at_ms,
        current_turn_queued_at_ms,
        current_turn_started_at_ms,
        started_at_ms,
    ) = reservation_snapshot;
    event.attempt_hash = Some(hash_component(&attempt_id));
    event.root_turn_hash = root_turn_hash;
    event.turn_hash = turn_hash;
    event.latency_ms = Some(now_ms.saturating_sub(created_at_ms));
    let execution_started_at_ms = current_turn_started_at_ms.or_else(|| {
        current_turn_queued_at_ms
            .is_none()
            .then_some(started_at_ms)
            .flatten()
    });
    if let Some(execution_started_at_ms) = execution_started_at_ms {
        event.attributes.insert(
            "duration.execution_ms".into(),
            Value::Number(now_ms.saturating_sub(execution_started_at_ms).into()),
        );
    }
    if let Some(queued_at_ms) = current_turn_queued_at_ms.or(Some(created_at_ms)) {
        let execution_started_at_ms = execution_started_at_ms.unwrap_or(now_ms);
        event.attributes.insert(
            "duration.queue_ms".into(),
            Value::Number(execution_started_at_ms.saturating_sub(queued_at_ms).into()),
        );
    }
    if prior_outcome.is_none() {
        event.error_code = Some("root_interrupt_abandoned".into());
        event.error_message = error_message;
    } else if !success {
        event.error_code = Some(outcome.failure_error_code().into());
        event.error_message = error_message;
    }
    TraceRecorder::new(state_root).record_best_effort(&event);

    Ok(Some(InterruptSettlement { agent_id_hash }))
}

pub(crate) struct ChildToolContext<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) agent_type: Option<&'a str>,
    pub(crate) transcript_path: Option<&'a str>,
    pub(crate) turn_id: Option<&'a str>,
    pub(crate) tool_name: &'a str,
    pub(crate) tool_input: Option<&'a Value>,
}

#[cfg(test)]
pub(crate) fn authorize_child_tool_with_context(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    context: ChildToolContext<'_>,
    now_ms: u64,
) -> Result<Option<String>> {
    authorize_child_tool(state_root, runtime_id, session_id, context, now_ms)
}

pub(crate) fn authorize_child_tool(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    context: ChildToolContext<'_>,
    now_ms: u64,
) -> Result<Option<String>> {
    let ChildToolContext {
        agent_id,
        agent_type,
        transcript_path,
        turn_id,
        tool_name,
        tool_input,
    } = context;
    let loaded_rules = rules::load_logged(state_root);
    let tool_class = rules::classify_tool_with_input(tool_name, tool_input);
    let inline_check = rules::write_runs_checks(tool_name, tool_input);
    let store = LedgerStore::open(state_root, session_id)?;
    let mut ledger = store.load(runtime_id, session_id, now_ms)?;
    let agent_hash = hash_component(agent_id);
    let mut bound_task = None;
    if let Some(current) = ledger.as_ref() {
        let candidates = identity_task_candidates(current, agent_id);
        if candidates.len() > 1 {
            let reason = format!(
                "{AGENT_ID_COLLISION_ERROR_CODE}: child 标识 `{agent_id}` 同时指向多个 attempt（{}）；相关活动权限已被 fence",
                candidates.iter().cloned().collect::<Vec<_>>().join(", ")
            );
            if let Some(current) = ledger.as_mut() {
                fence_identity_conflict(current, &candidates, now_ms, &reason);
                store.save(current, now_ms)?;
            }
            return Ok(Some(reason));
        }
        bound_task = candidates.into_iter().next();
        if bound_task.is_none() {
            bound_task = task_id_from_subagent_transcript(
                state_root,
                session_id,
                agent_id,
                agent_type,
                transcript_path,
                current,
            );
        }
    }
    if let (Some(expected_role), Some(task_id), Some(current)) =
        (agent_type, bound_task.as_deref(), ledger.as_ref())
        && current
            .reservations
            .get(task_id)
            .is_some_and(|reservation| reservation.role != expected_role)
    {
        let reason = format!(
            "{AGENT_ID_COLLISION_ERROR_CODE}: child 上报角色 `{expected_role}` 与 attempt `{task_id}` 的绑定角色不一致；该 attempt 已被 fence。"
        );
        if let Some(current) = ledger.as_mut() {
            fence_identity_conflict(
                current,
                &BTreeSet::from([task_id.to_string()]),
                now_ms,
                &reason,
            );
            store.save(current, now_ms)?;
        }
        return Ok(Some(reason));
    }
    let mut started_followup = false;
    if let Some(task_id) = bound_task.as_deref()
        && let Some(current) = ledger.as_mut()
    {
        let conflicting_binding = current
            .reservations
            .get(task_id)
            .and_then(|reservation| reservation.agent_id_hash.as_deref())
            .is_some_and(|bound_hash| {
                bound_hash != agent_hash && !is_provisional_task_binding(bound_hash, task_id)
            });
        if conflicting_binding {
            let reason = format!(
                "{AGENT_ID_COLLISION_ERROR_CODE}: child agent_id 与 attempt `{task_id}` 的既有运行时身份不一致；该 attempt 已被 fence"
            );
            fence_identity_conflict(
                current,
                &BTreeSet::from([task_id.to_string()]),
                now_ms,
                &reason,
            );
            store.save(current, now_ms)?;
            return Ok(Some(reason));
        }
        if let Some(reservation) = current.reservations.get_mut(task_id)
            && reservation.resume_pending(now_ms)
        {
            reservation.reopen_for_followup(now_ms);
            store.save(current, now_ms)?;
        }
        if let Some(reservation) = current.reservations.get_mut(task_id)
            && reservation.state.is_active()
            && reservation.fenced_at_ms.is_none()
            && reservation.agent_id_hash.as_deref() != Some(agent_hash.as_str())
        {
            if reservation.state == ReservationState::Pending {
                reservation.state = ReservationState::Running;
            }
            reservation.agent_id_hash = Some(agent_hash);
            reservation.pending_init_observed_at_ms = None;
            reservation.started_at_ms.get_or_insert(now_ms);
            reservation.updated_at_ms = now_ms;
            store.save(current, now_ms)?;
        }
        if let (Some(reservation), Some(turn_id)) = (current.reservations.get_mut(task_id), turn_id)
        {
            let turn_hash = hash_component(turn_id);
            let mut changed = false;
            if reservation.current_turn_id_hash.as_deref() != Some(turn_hash.as_str()) {
                let unresolved = reservation.followup_turn_is_unresolved();
                if reservation
                    .retired_turn_id_hashes
                    .contains(turn_hash.as_str())
                {
                    return Ok(Some(format!(
                        "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 资源门禁：child turn `{turn_id}` 不属于 attempt `{}` 的当前轮，禁止使用旧轮凭证恢复工具权限。",
                        reservation.attempt_id
                    )));
                }
                if unresolved {
                    reservation.current_turn_queued_at_ms =
                        reservation.resume_requested_at_ms.take().or(Some(now_ms));
                    reservation.current_turn_started_at_ms = None;
                }
                started_followup = reservation.followup_count > 0
                    && reservation.current_turn_started_at_ms.is_none();
                if let Some(previous) = reservation.current_turn_id_hash.replace(turn_hash.clone())
                {
                    reservation.retired_turn_id_hashes.insert(previous);
                }
                reservation.token_usage = reservation.usage_by_turn.get(&turn_hash).cloned();
                reservation.current_turn_queued_at_ms.get_or_insert(now_ms);
                reservation.current_turn_started_at_ms.get_or_insert(now_ms);
                changed = true;
            }
            if changed {
                reservation.updated_at_ms = now_ms;
                store.save(current, now_ms)?;
            }
        } else if let Some(reservation) = current.reservations.get_mut(task_id)
            && turn_id.is_none()
            && reservation.bind_anonymous_turn(now_ms)
        {
            store.save(current, now_ms)?;
        }
    }
    let bound_reservation = bound_task.as_ref().and_then(|task_id| {
        ledger
            .as_ref()
            .and_then(|ledger| ledger.reservations.get(task_id))
    });
    if started_followup && let Some(reservation) = bound_reservation {
        let trace = reservation_trace(reservation);
        let mut event = SubagentTraceEvent::new(
            now_ms,
            &trace,
            TraceEventKind::Resumed,
            ExecutionStatus::Running,
            runtime_id,
            session_id,
            &reservation.task_id,
            Some(agent_id),
            Some(&reservation.role),
        );
        associate_trace_event(&mut event, reservation);
        attach_duration_attributes(&mut event, reservation, now_ms);
        event
            .attributes
            .insert("resume.source".into(), Value::String("child_tool".into()));
        TraceRecorder::new(state_root).record_best_effort(&event);
    }
    let role = bound_reservation.map(|reservation| reservation.role.as_str());
    let decision = loaded_rules.rules.evaluate(&RuleContext {
        actor: RuleActor::Child,
        role,
        tool_name,
        tool_class,
    });
    let command_decision = inline_check.then(|| {
        loaded_rules.rules.evaluate(&RuleContext {
            actor: RuleActor::Child,
            role,
            tool_name,
            tool_class: ToolClass::Command,
        })
    });
    let effective_decision = command_decision
        .as_ref()
        .filter(|decision| decision.effect == RuleEffect::Deny)
        .unwrap_or(&decision);
    let capability_denial = match tool_class {
        ToolClass::Read => match bound_reservation {
            None => Some(format!(
                "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 资源门禁：当前 child 无法通过派生回执或生命周期 transcript 与有效活动 attempt 安全关联，禁止执行读取工具。请停止本次调用并把错误码返回主代理；不要猜测 task 归属绕过身份绑定。"
            )),
            Some(reservation)
                if !reservation.state.is_active() || reservation.fenced_at_ms.is_some() =>
            {
                Some(format!(
                    "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 资源门禁：attempt `{}` 已终态、过期或被 fence，禁止继续读取。",
                    reservation.attempt_id
                ))
            }
            Some(reservation) if !reservation_declares_read(reservation) => Some(format!(
                "Codey 能力门禁：attempt `{}` 未声明 `files.read` capability，禁止读取工具 `{tool_name}`。",
                reservation.attempt_id
            )),
            Some(_) => None,
        },
        ToolClass::Visual => match bound_reservation {
            None => Some(format!(
                "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 视觉门禁：当前 child 未绑定有效 attempt，禁止视觉工具 `{tool_name}`。请停止调用并把错误码返回主代理。"
            )),
            Some(reservation)
                if !reservation.state.is_active() || reservation.fenced_at_ms.is_some() =>
            {
                Some(format!(
                    "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 视觉门禁：attempt `{}` 已终态、过期或被 fence，禁止继续使用视觉工具。",
                    reservation.attempt_id
                ))
            }
            Some(reservation) if !reservation_declares_visual(reservation) => Some(format!(
                "Codey 视觉门禁：attempt `{}` 未声明 `visual.inspect` capability，禁止工具 `{tool_name}`。请改派视觉角色或由主代理接管。",
                reservation.attempt_id
            )),
            Some(_) => None,
        },
        ToolClass::Command => match bound_reservation {
            None => Some(format!(
                "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 能力门禁：当前 child 没有由派生结果或生命周期事件绑定的有效 attempt，禁止执行命令。不要重试命令或等待门禁自行恢复；请立即把该错误码返回主代理，由主代理使用全新的 task_name 重新派生或直接接管。"
            )),
            Some(reservation)
                if !reservation.state.is_active() || reservation.fenced_at_ms.is_some() =>
            {
                Some(format!(
                    "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 能力门禁：attempt `{}` 已终态、过期或被 fence，禁止继续执行命令。不要重试或等待恢复；请立即把该错误码返回主代理。",
                    reservation.attempt_id
                ))
            }
            Some(reservation) if !reservation_declares_command(reservation) => Some(format!(
                "Codey 能力门禁：attempt `{}` 未声明 command.execute capability，禁止工具 `{tool_name}`。读取被拒绝时不得用 Bash 回退；应由根代理修正契约或直接接管。",
                reservation.attempt_id
            )),
            Some(_) => None,
        },
        ToolClass::Network => match bound_reservation {
            None => Some(format!(
                "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 网络门禁：当前 child 未绑定有效 attempt，禁止执行网络工具 `{tool_name}`。请停止本次调用并把错误码返回主代理。"
            )),
            Some(reservation)
                if !reservation.state.is_active() || reservation.fenced_at_ms.is_some() =>
            {
                Some(format!(
                    "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 网络门禁：attempt `{}` 已终态、过期或被 fence，禁止继续访问网络。",
                    reservation.attempt_id
                ))
            }
            Some(reservation) if !reservation_declares_read(reservation) => Some(format!(
                "Codey 网络门禁：attempt `{}` 未声明 `files.read` capability，禁止网络读取工具 `{tool_name}`。",
                reservation.attempt_id
            )),
            Some(_) => None,
        },
        ToolClass::Write | ToolClass::Unknown => match bound_reservation {
            None => Some(format!(
                "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 能力/资源门禁：当前 child 未绑定有效 attempt，禁止执行写入工具。不要重试写入或等待门禁自行恢复；请立即把该错误码返回主代理，由主代理使用全新的 task_name 重新派生或直接接管。"
            )),
            Some(reservation)
                if !reservation.state.is_active() || reservation.fenced_at_ms.is_some() =>
            {
                Some(format!(
                    "{UNBOUND_ATTEMPT_ERROR_CODE}: Codey 能力/资源门禁：attempt `{}` 已终态、过期或被 fence，禁止恢复写权限。不要重试或等待恢复；请立即把该错误码返回主代理。",
                    reservation.attempt_id
                ))
            }
            Some(reservation)
                if tool_class == ToolClass::Write && !reservation_declares_write(reservation) =>
            {
                Some(format!(
                "Codey 能力门禁：attempt `{}` 当前不具备写入权限，工具 `{tool_name}` 未执行。请停止在本子代理内重试写入，把修改建议和证据返回主代理，由主代理完成写入。",
                reservation.attempt_id
                ))
            }
            Some(reservation) if inline_check && !reservation_declares_command(reservation) => Some(format!(
                "Codey 能力门禁：当前子代理没有 command.execute 权限，不能在 {tool_name} 中运行检查。"
            )),
            Some(_) => None,
        },
        ToolClass::Collaboration if !safe_child_reporting_tool(tool_name, tool_input) => {
            Some(
                "Codey 子代理协作门禁：child 只能使用 `agents.send_message` 向 `/root` 回报；不得查看、等待、中断、追派或向其他代理发送消息。"
                    .to_string(),
            )
        }
        _ => None,
    };
    let trace = bound_reservation
        .map(reservation_trace)
        .unwrap_or_else(|| TraceContext::new(None));
    let audit_task = bound_task.as_deref().unwrap_or("unbound");
    let mut audit = SubagentTraceEvent::new(
        now_ms,
        &trace,
        TraceEventKind::RuleEvaluated,
        if effective_decision.effect == RuleEffect::Allow && capability_denial.is_none() {
            ExecutionStatus::Running
        } else {
            ExecutionStatus::Failed
        },
        runtime_id,
        session_id,
        audit_task,
        Some(agent_id),
        role,
    );
    audit.attributes.insert(
        "rule.id".into(),
        Value::String(effective_decision.rule_id.clone()),
    );
    audit.attributes.insert(
        "rule.priority".into(),
        Value::Number(effective_decision.priority.into()),
    );
    audit.attributes.insert(
        "rule.effect".into(),
        Value::String(format!("{:?}", effective_decision.effect).to_ascii_lowercase()),
    );
    audit.attributes.insert(
        "rule.conflicts".into(),
        Value::Array(
            effective_decision
                .conflicts
                .iter()
                .cloned()
                .map(Value::String)
                .collect(),
        ),
    );
    audit.attributes.insert(
        "tool.class".into(),
        Value::String(format!("{:?}", tool_class).to_ascii_lowercase()),
    );
    audit.attributes.insert(
        "rules.revision".into(),
        Value::Number(loaded_rules.rules.revision.into()),
    );
    if let Some(reservation) = bound_reservation {
        audit.attributes.insert(
            "reservation.policy_revision".into(),
            Value::Number(reservation.policy_revision.into()),
        );
        audit.attributes.insert(
            "fencing.token".into(),
            Value::Number(reservation.fencing_token.into()),
        );
        audit.attributes.insert(
            "capabilities".into(),
            Value::Array(
                reservation
                    .capabilities
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
        audit.attempt_hash = Some(hash_component(&reservation.attempt_id));
        audit.root_turn_hash = reservation.root_turn_id_hash.clone();
    }
    if let Some(turn_id) = turn_id {
        audit.turn_hash = Some(hash_component(turn_id));
    }
    if capability_denial.is_some() || effective_decision.effect == RuleEffect::Deny {
        TraceRecorder::new(state_root).record_best_effort(&audit);
    }
    if let Some(reason) = capability_denial {
        return Ok(Some(reason));
    }
    if effective_decision.effect == RuleEffect::Deny {
        return Ok(Some(format!(
            "Codey 规则门禁：规则 `{}`（优先级 {}）拒绝工具 `{tool_name}`：{}",
            effective_decision.rule_id, effective_decision.priority, effective_decision.explanation
        )));
    }
    Ok(None)
}

pub(crate) fn settle_turn(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
) -> Result<()> {
    let store = LedgerStore::open(state_root, session_id)?;
    let Some(ledger) = store.load(runtime_id, session_id, now_ms)? else {
        return Ok(());
    };
    anyhow::ensure!(
        !ledger_has_outstanding(&ledger),
        "Codey 子代理仍有未结算的活动 attempt"
    );
    // Successful children stay addressable for `followup_task` in later turns
    // of this session; everything else is dropped as before.
    let runtime_generation = ledger.runtime_generation;
    let mut ledger = ledger;
    ledger
        .reservations
        .retain(|_, reservation| reservation.resumable(runtime_generation));
    if ledger.reservations.is_empty() {
        return store.remove();
    }
    for reservation in ledger.reservations.values_mut() {
        reservation.resume_requested_at_ms = None;
    }
    ledger.issued_task_ids = ledger.reservations.keys().cloned().collect();
    store.save(&mut ledger, now_ms)
}

pub(crate) fn end_session(
    state_root: &Path,
    runtime_id: &str,
    session_id: &str,
    now_ms: u64,
) -> Result<()> {
    LedgerStore::open(state_root, session_id)?
        .remove_for_session_end(runtime_id, session_id, now_ms)
}

fn ledger_has_outstanding(ledger: &SessionLedger) -> bool {
    ledger
        .reservations
        .values()
        .any(|reservation| !reservation.state.is_settled())
}

fn reservation_declares_command(reservation: &Reservation) -> bool {
    reservation
        .capabilities
        .iter()
        .any(|capability| capability == "command.execute")
}

fn reservation_declares_read(reservation: &Reservation) -> bool {
    reservation
        .capabilities
        .iter()
        .any(|capability| capability == "files.read")
}

fn reservation_declares_visual(reservation: &Reservation) -> bool {
    reservation
        .capabilities
        .iter()
        .any(|capability| capability == "visual.inspect")
}

fn reservation_declares_write(reservation: &Reservation) -> bool {
    reservation
        .capabilities
        .iter()
        .any(|capability| capability == "workspace.write")
}

fn associate_trace_event(event: &mut SubagentTraceEvent, reservation: &Reservation) {
    event.attempt_hash = Some(hash_component(&reservation.attempt_id));
    event.root_turn_hash = reservation.root_turn_id_hash.clone();
    event.turn_hash = reservation.current_turn_id_hash.clone();
}

fn attach_duration_attributes(
    event: &mut SubagentTraceEvent,
    reservation: &Reservation,
    now_ms: u64,
) {
    let execution_started_at_ms = reservation.current_turn_started_at_ms.or_else(|| {
        reservation
            .current_turn_queued_at_ms
            .is_none()
            .then_some(reservation.started_at_ms)
            .flatten()
    });
    if let Some(started_at_ms) = execution_started_at_ms {
        event.attributes.insert(
            "duration.execution_ms".into(),
            Value::Number(now_ms.saturating_sub(started_at_ms).into()),
        );
    }
    if let Some(queued_at_ms) = reservation
        .current_turn_queued_at_ms
        .or(Some(reservation.created_at_ms))
    {
        let execution_started_at_ms = execution_started_at_ms.unwrap_or(now_ms);
        event.attributes.insert(
            "duration.queue_ms".into(),
            Value::Number(execution_started_at_ms.saturating_sub(queued_at_ms).into()),
        );
    }
}

fn reservation_trace(reservation: &Reservation) -> TraceContext {
    TraceContext {
        trace_id: if reservation.trace_id.is_empty() {
            hash_component(&reservation.task_id)
        } else {
            reservation.trace_id.clone()
        },
        parent_id: reservation.parent_id.clone(),
    }
}

pub(crate) fn safe_child_reporting_tool(tool_name: &str, tool_input: Option<&Value>) -> bool {
    if rules::normalize_tool_name(tool_name) != "send_message" {
        return false;
    }
    let target = tool_input.and_then(Value::as_object).and_then(|values| {
        values.iter().find_map(|(key, value)| {
            (normalized_identifier(key) == "target")
                .then(|| value.as_str().map(str::trim))
                .flatten()
        })
    });
    target.is_some_and(|target| matches!(target.trim_end_matches('/'), "root" | "/root"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn spawn_input(task: &str, role: &str) -> Value {
        json!({
            "task_name": task,
            "agent_type": role,
            "message": "Do the bounded task."
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn admit_and_bind(
        state_root: &Path,
        session_id: &str,
        task_id: &str,
        role: &str,
        agent_id: &str,
        workspace: &str,
        active_agents: usize,
        now_ms: u64,
    ) {
        let input = spawn_input(task_id, role);
        assert_eq!(
            pre_spawn_with_workspace(
                state_root,
                "runtime-a",
                session_id,
                Some(&input),
                Some(workspace),
                active_agents,
                now_ms,
            )
            .unwrap(),
            None
        );
        post_spawn(
            state_root,
            "runtime-a",
            session_id,
            Some(&input),
            Some(&json!({ "agent_id": agent_id })),
            now_ms + 1,
        )
        .unwrap();
    }

    #[test]
    fn native_capsule_assigns_the_same_capabilities_to_every_role() {
        let temp = tempdir().unwrap();
        let rules = rules::load(temp.path()).rules;
        for role in crate::config::SUBAGENT_ROLE_IDS {
            let task =
                prepare_task_capsule(Some(&spawn_input("task", role)), Some("/repo"), &rules)
                    .unwrap();
            assert_eq!(
                task.capabilities,
                [
                    "command.execute",
                    "files.read",
                    "workspace.write",
                    "visual.inspect",
                ],
                "{role}"
            );
        }
    }

    #[test]
    fn analysis_roles_can_use_tools_and_still_require_an_active_attempt() {
        let temp = tempdir().unwrap();
        let root = temp.path();
        admit_and_bind(
            root,
            "visual-session",
            "visual_reader",
            "codey_reviewer",
            "visual-agent",
            "/repo",
            0,
            10,
        );
        for tool_name in [
            "functions.view_image",
            "mcp__cua_repl__js",
            "mcp__codex_app__open_in_codex",
        ] {
            assert_eq!(
                authorize_child_tool_with_context(
                    root,
                    "runtime-a",
                    "visual-session",
                    ChildToolContext {
                        agent_id: "visual-agent",
                        agent_type: Some("codey_reviewer"),
                        transcript_path: None,
                        turn_id: Some("visual-turn"),
                        tool_name,
                        tool_input: None,
                    },
                    20,
                )
                .unwrap(),
                None,
                "{tool_name}"
            );
        }

        admit_and_bind(
            root,
            "scan-session",
            "plain_reader",
            "codey_explorer",
            "scan-agent",
            "/scan-repo",
            0,
            30,
        );
        for tool_name in [
            "mcp__cua_repl__js",
            "apply_patch",
            "exec_command",
            "mcp__custom__tool",
        ] {
            let context = || ChildToolContext {
                agent_id: "scan-agent",
                agent_type: Some("codey_explorer"),
                transcript_path: None,
                turn_id: Some("scan-turn"),
                tool_name,
                tool_input: None,
            };
            assert_eq!(
                authorize_child_tool_with_context(root, "runtime-a", "scan-session", context(), 40)
                    .unwrap(),
                None,
                "{tool_name}"
            );
        }
        subagent_stopped(root, "runtime-a", "scan-session", "scan-agent", 41).unwrap();
        for tool_name in [
            "mcp__cua_repl__js",
            "apply_patch",
            "exec_command",
            "mcp__custom__tool",
        ] {
            let denial = authorize_child_tool_with_context(
                root,
                "runtime-a",
                "scan-session",
                ChildToolContext {
                    agent_id: "scan-agent",
                    agent_type: Some("codey_explorer"),
                    transcript_path: None,
                    turn_id: Some("scan-turn"),
                    tool_name,
                    tool_input: None,
                },
                42,
            )
            .unwrap()
            .unwrap();
            assert!(
                denial.contains(UNBOUND_ATTEMPT_ERROR_CODE),
                "{tool_name}: {denial}"
            );
        }
    }

    #[test]
    fn olem_tool_permissions_follow_arguments_and_capabilities() {
        let temp = tempdir().unwrap();
        let root = temp.path();
        admit_and_bind(
            root,
            "olem-session",
            "olem_task",
            "codey_worker",
            "olem-agent",
            "/repo",
            0,
            10,
        );
        for (tool_name, tool_input) in [
            ("mcp__olem__olem_explore", None),
            ("mcp__olem__olem_impact", Some(json!({"symbols": ["foo"]}))),
            (
                "mcp__olem__olem_impact",
                Some(json!({"symbols": ["foo"], "run_checks": true})),
            ),
            ("mcp__olem__olem_apply", Some(json!({"edits": []}))),
            (
                "mcp__olem__olem_apply",
                Some(json!({"edits": [], "verify": "affected"})),
            ),
            ("mcp__olem__olem_verify", Some(json!({"scope": "affected"}))),
            ("mcp__olem__olem_exec", Some(json!({"command": ["pwd"]}))),
            (
                "mcp__olem__olem_code_mode",
                Some(json!({"code": "return 1;"})),
            ),
        ] {
            assert_eq!(
                authorize_child_tool_with_context(
                    root,
                    "runtime-a",
                    "olem-session",
                    ChildToolContext {
                        agent_id: "olem-agent",
                        agent_type: Some("codey_worker"),
                        transcript_path: None,
                        turn_id: Some("olem-turn"),
                        tool_name,
                        tool_input: tool_input.as_ref(),
                    },
                    20,
                )
                .unwrap(),
                None,
                "{tool_name}"
            );
        }

        let store = LedgerStore::open(root, "olem-session").unwrap();
        let mut ledger = store
            .load("runtime-a", "olem-session", 21)
            .unwrap()
            .unwrap();
        ledger
            .reservations
            .get_mut("olem_task")
            .unwrap()
            .capabilities
            .retain(|capability| capability != "command.execute");
        store.save(&mut ledger, 21).unwrap();
        drop(store);
        for (tool_name, input, needs_command) in [
            ("mcp__olem__olem_apply", json!({"edits": []}), false),
            (
                "mcp__olem__olem_apply",
                json!({"edits": [], "verify": "affected"}),
                true,
            ),
            (
                "mcp__olem__olem_apply",
                json!({"edits": [{"verify": "full"}]}),
                true,
            ),
            (
                "mcp__olem__olem_impact",
                json!({"paths": ["src/lib.rs"]}),
                false,
            ),
            ("mcp__olem__olem_impact", json!({"run_checks": true}), true),
            ("mcp__olem__olem_verify", json!({}), true),
            ("mcp__olem__olem_exec", json!({"command": ["pwd"]}), true),
            (
                "mcp__olem__olem_code_mode",
                json!({"code": "return 1"}),
                true,
            ),
        ] {
            let result = authorize_child_tool_with_context(
                root,
                "runtime-a",
                "olem-session",
                ChildToolContext {
                    agent_id: "olem-agent",
                    agent_type: Some("codey_worker"),
                    transcript_path: None,
                    turn_id: Some("olem-turn"),
                    tool_name,
                    tool_input: Some(&input),
                },
                22,
            )
            .unwrap();
            if needs_command {
                assert!(
                    result
                        .as_deref()
                        .is_some_and(|s| s.contains("command.execute")),
                    "{tool_name}: {result:?}"
                );
            } else {
                assert_eq!(result, None, "{tool_name}");
            }
        }
    }

    #[test]
    fn an_unparseable_ledger_in_another_session_does_not_block_spawns() {
        let temp = tempdir().unwrap();
        let stale_session = temp.path().join("deadbeef");
        std::fs::create_dir_all(&stale_session).unwrap();
        std::fs::write(stale_session.join(LEDGER_FILE), b"{not json").unwrap();
        assert_eq!(
            pre_spawn_with_workspace(
                temp.path(),
                "runtime-a",
                "session-a",
                Some(&spawn_input("writer_a", "codey_worker")),
                Some("/repo"),
                0,
                10,
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn analysis_roles_do_not_reserve_writing_at_spawn() {
        let temp = tempdir().unwrap();
        assert_eq!(
            pre_spawn_with_workspace(
                temp.path(),
                "runtime-a",
                "session-b",
                Some(&spawn_input("writer_a", "codey_explorer")),
                Some("/repo"),
                0,
                10,
            )
            .unwrap(),
            None
        );
        let admission = pre_spawn_with_workspace(
            temp.path(),
            "runtime-a",
            "session-a",
            Some(&spawn_input("writer_b", "codey_reviewer")),
            Some("/repo"),
            1,
            11,
        )
        .unwrap();
        assert_eq!(admission, None);
        assert_eq!(
            pre_spawn_with_workspace(
                temp.path(),
                "runtime-a",
                "session-c",
                Some(&spawn_input("writer_c", "codey_worker")),
                Some("/other-repo"),
                0,
                12,
            )
            .unwrap(),
            None
        );
        assert_eq!(
            pre_spawn_with_workspace(
                temp.path(),
                "runtime-b",
                "session-d",
                Some(&spawn_input("writer_d", "codey_worker")),
                Some("/repo"),
                0,
                13,
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn terminal_lifecycle_settles_without_a_batch_decision() {
        let temp = tempdir().unwrap();
        let input = spawn_input("read_task", "codey_explorer");
        assert_eq!(
            pre_spawn(temp.path(), "runtime-a", "session-a", Some(&input), 0, 10).unwrap(),
            None
        );
        post_spawn(
            temp.path(),
            "runtime-a",
            "session-a",
            Some(&input),
            Some(&json!({ "agent_id": "agent-a" })),
            11,
        )
        .unwrap();
        subagent_stopped(temp.path(), "runtime-a", "session-a", "agent-a", 12).unwrap();
        settle_turn(temp.path(), "runtime-a", "session-a", 13).unwrap();
        assert!(
            LedgerStore::open(temp.path(), "session-a")
                .unwrap()
                .load("runtime-a", "session-a", 14)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn terminal_analysis_agent_releases_a_concurrency_slot_immediately() {
        let temp = tempdir().unwrap();
        let session = "read-refill";
        for (index, (task, agent)) in [("read_a", "agent-a"), ("read_b", "agent-b")]
            .into_iter()
            .enumerate()
        {
            admit_and_bind(
                temp.path(),
                session,
                task,
                "codey_explorer",
                agent,
                &format!("/repo-{index}"),
                index,
                10 + index as u64 * 10,
            );
        }

        let refill = spawn_input("read_d", "codey_explorer");
        let denial = pre_spawn_with_workspace(
            temp.path(),
            "runtime-a",
            session,
            Some(&refill),
            Some("/repo-new"),
            2,
            40,
        )
        .unwrap()
        .unwrap();
        assert!(denial.contains("并发上限 2"));

        subagent_stopped(temp.path(), "runtime-a", session, "agent-a", 41).unwrap();
        assert_eq!(
            pre_spawn_with_workspace(
                temp.path(),
                "runtime-a",
                session,
                Some(&refill),
                Some("/repo-new"),
                1,
                42,
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn mixed_limit_recomputes_after_the_writer_stops() {
        let temp = tempdir().unwrap();
        let session = "mixed-refill";
        admit_and_bind(
            temp.path(),
            session,
            "writer_a",
            "codey_worker",
            "agent-writer",
            "/write-repo",
            0,
            10,
        );
        admit_and_bind(
            temp.path(),
            session,
            "read_a",
            "codey_explorer",
            "agent-reader",
            "/read-repo",
            1,
            20,
        );

        let read_refill = spawn_input("read_b", "codey_explorer");
        let denial = pre_spawn_with_workspace(
            temp.path(),
            "runtime-a",
            session,
            Some(&read_refill),
            Some("/refill-repo"),
            2,
            30,
        )
        .unwrap()
        .unwrap();
        assert!(denial.contains("并发上限 2"));

        subagent_stopped(temp.path(), "runtime-a", session, "agent-writer", 31).unwrap();
        assert_eq!(
            pre_spawn_with_workspace(
                temp.path(),
                "runtime-a",
                session,
                Some(&read_refill),
                Some("/refill-repo"),
                1,
                32,
            )
            .unwrap(),
            None
        );

        let writer_refill = spawn_input("writer_b", "codey_worker");
        let denial = pre_spawn_with_workspace(
            temp.path(),
            "runtime-a",
            session,
            Some(&writer_refill),
            Some("/write-repo"),
            2,
            33,
        )
        .unwrap()
        .unwrap();
        assert!(denial.contains("并发上限 2"));
    }

    #[test]
    fn reporting_is_limited_to_root() {
        assert!(safe_child_reporting_tool(
            "agents.send_message",
            Some(&json!({ "target": "/root" }))
        ));
        assert!(!safe_child_reporting_tool(
            "agents.send_message",
            Some(&json!({ "target": "/root/peer" }))
        ));
    }

    #[test]
    fn coordination_paths_are_normalized() {
        assert_eq!(
            normalize_absolute_path("/repo/src/../tests").unwrap(),
            "/repo/tests"
        );
        assert!(normalize_absolute_path("../repo").is_err());
    }

    #[test]
    fn opening_a_ledger_removes_crash_temps_created_after_an_earlier_sweep() {
        let temp = tempdir().unwrap();
        drop(LedgerStore::open(temp.path(), "session-a").unwrap());
        let session_dir = fs::read_dir(temp.path())
            .unwrap()
            .find_map(|entry| {
                let entry = entry.ok()?;
                entry.file_type().ok()?.is_dir().then(|| entry.path())
            })
            .unwrap();
        let stale = session_dir.join(format!(".{LEDGER_FILE}.codey-crash.tmp"));
        fs::write(&stale, b"partial").unwrap();
        drop(LedgerStore::open(temp.path(), "session-a").unwrap());
        assert!(!stale.exists());
        let later = session_dir.join(format!(".{LEDGER_FILE}.codey-later.tmp"));
        fs::write(&later, b"partial").unwrap();
        drop(LedgerStore::open(temp.path(), "session-a").unwrap());
        assert!(!later.exists());
    }
}
