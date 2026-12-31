use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::uuid::Uuid;
use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::config::RouteRequestLogConfig;
use crate::route_request_log::{
    RouteRequestLogClearResult, RouteRequestLogController, clear_route_request_log_files,
};
use crate::session_transfer::start_import_transfer;

struct DirectRequestLogBackend {
    recording_enabled: bool,
}

impl RequestLogClearBackend for DirectRequestLogBackend {
    fn clear_all_request_logs(&self, roots: &StorageCleanupRoots) -> RouteRequestLogClearResult {
        clear_route_request_log_files(&roots.codey_state_dir, self.recording_enabled)
    }
}

struct PrecomputedBackend(RouteRequestLogClearResult);

impl RequestLogClearBackend for PrecomputedBackend {
    fn clear_all_request_logs(&self, _roots: &StorageCleanupRoots) -> RouteRequestLogClearResult {
        self.0.clone()
    }
}

struct TestSandbox {
    _temp: TempDir,
    roots: StorageCleanupRoots,
    user_project_dir: PathBuf,
}

impl TestSandbox {
    fn new(current_version: &str) -> Self {
        let temp = tempfile::tempdir().expect("create tempdir");
        let codex_home = temp.path().join("codex-home");
        let codey_config_dir = temp.path().join("codey-config");
        let codey_state_dir = temp.path().join("codey-state");
        let user_project_dir = temp.path().join("user-workspace");
        fs::create_dir_all(&codex_home).unwrap();
        fs::create_dir_all(&codey_config_dir).unwrap();
        fs::create_dir_all(&codey_state_dir).unwrap();
        fs::create_dir_all(&user_project_dir).unwrap();
        Self {
            _temp: temp,
            roots: StorageCleanupRoots {
                codex_home,
                codey_config_dir,
                codey_state_dir,
                codey_runtime_dir: None,
                codex_app_data_dir: None,
                codex_app_cache_dir: None,
                codex_bundle_cache_dir: None,
                codex_app_logs_dir: None,
                legacy_codey_dir: None,
                current_version: current_version.to_string(),
                available_update_version: None,
                shutting_down_for_update: false,
            },
            user_project_dir,
        }
    }
}

fn snapshot_tree_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if meta.file_type().is_symlink() {
                out.insert(format!("symlink:{rel}"), Vec::new());
            } else if meta.is_dir() {
                out.insert(format!("dir:{rel}"), Vec::new());
                walk(base, &path, out);
            } else if meta.is_file() {
                out.insert(format!("file:{rel}"), fs::read(&path).unwrap());
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(root, root, &mut map);
    map
}

fn set_file_age(path: &Path, age: Duration) {
    let target_time = SystemTime::now().checked_sub(age).unwrap();
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(target_time).unwrap();
}

// 场景 1：只扫描、取消扫描或在预览页返回 -> 测试文件内容均保留，实际删除次数为零，不触发已有自动清理函数
#[test]
fn scenario_1_scan_cancel_and_preview_return_have_zero_side_effects() {
    let sb = TestSandbox::new("0.5.0");

    // 1) 超 6 小时的传输残片（若误调 prepare_transfer_directory 会被静默删掉）
    let transfer_dir = sb.roots.codex_home.join("tmp/codey-session-transfers");
    fs::create_dir_all(&transfer_dir).unwrap();
    let stale_part = transfer_dir.join(format!("export-{}.part", Uuid::new_v4()));
    fs::write(&stale_part, b"partial-export-payload").unwrap();
    set_file_age(&stale_part, Duration::from_secs(8 * 3600));

    // 2) 缺失正文的会话索引（若误调 session_index_cleanup::cleanup 会写锁、建备份或写 marker）
    fs::write(
        sb.roots.codex_home.join("session_index.jsonl"),
        "{\"id\":\"01900000-0000-7000-8000-000000000001\",\"thread_name\":\"Ghost\",\"updated_at\":\"2026-12-01T00:00:00Z\"}\n",
    )
    .unwrap();

    // 3) 无 .lock 文件的插件日志目录（若误以 create(true) 探测会多创建 .lock 文件）
    let plugin_logs = sb
        .roots
        .codey_state_dir
        .join("codey-plugins/installed/demo-plugin/logs");
    fs::create_dir_all(&plugin_logs).unwrap();
    fs::write(plugin_logs.join("host.log"), b"plugin diagnostic line\n").unwrap();

    // 4) 旧更新安装包与页面补丁缓存
    let old_update_dir = sb.roots.codey_config_dir.join("updates/v0.4.0");
    fs::create_dir_all(&old_update_dir).unwrap();
    fs::write(old_update_dir.join("Codey-0.4.0-macos.zip"), b"zip-bytes").unwrap();

    let patch_dir = sb.roots.codey_state_dir.join("renderer-patch-cache");
    fs::create_dir_all(&patch_dir).unwrap();
    let tag = "0123456789abcdef";
    fs::write(
        patch_dir.join(format!("{tag}-24191.589dcc9878.js")),
        b"patched",
    )
    .unwrap();
    fs::write(
        patch_dir.join(format!("{tag}-24191.589dcc9878.js.meta.json")),
        b"{\"unchanged\":false,\"length\":7}",
    )
    .unwrap();

    let before = snapshot_tree_bytes(sb._temp.path());

    // 完整扫描并在预览阶段放弃（丢弃 snapshot）
    let cancel = CancelFlag::new();
    let (report, snapshot) =
        scan_storage_cleanup("scan-1".to_string(), sb.roots.clone(), &cancel).expect("scan ok");
    assert_eq!(report.recommended.len(), 3);
    assert_eq!(report.manual.len(), 1);
    assert!(
        report
            .protected
            .iter()
            .any(|item| item.category == CleanupCategory::MissingRolloutIndex && item.count == 1)
    );
    drop(snapshot);

    // 取消中的扫描立即中断返回 None
    let cancelled = CancelFlag::new();
    cancelled.cancel();
    assert!(
        scan_storage_cleanup("scan-cancelled".to_string(), sb.roots.clone(), &cancelled).is_none()
    );

    let after = snapshot_tree_bytes(sb._temp.path());
    assert_eq!(
        before, after,
        "只扫描、取消扫描或预览返回不得删除、修改或新增任何文件（含 .lock / marker / backup）"
    );
}

pub(crate) fn write_runtime_copy(root: &Path, name: &str, age: Duration) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let names = [
        "codex.exe",
        "codex-code-mode-host.exe",
        "codex-windows-sandbox-setup.exe",
        "codex-command-runner.exe",
    ];
    for file in names {
        fs::write(dir.join(file), format!("runtime:{name}:{file}")).unwrap();
    }
    fs::write(
        dir.join(".codey-staged.json"),
        json!({
            "version": 1,
            "files": names.iter().map(|name| json!({
                "name": name,
                "len": fs::metadata(dir.join(name)).unwrap().len(),
                "source_modified_ms": 1,
                "sha256": "0".repeat(64),
            })).collect::<Vec<_>>(),
        })
        .to_string(),
    )
    .unwrap();
    for entry in fs::read_dir(&dir).unwrap() {
        set_file_age(&entry.unwrap().path(), age);
    }
    dir
}

#[test]
fn runtime_cleanup_preserves_the_whole_copy_when_the_snapshot_changes_or_staging_holds_the_lock() {
    let mut sb = TestSandbox::new("0.5.0");
    let root = sb._temp.path().join("codey-runtime");
    sb.roots.codey_runtime_dir = Some(root.clone());
    let old = Duration::from_secs(3 * 24 * 3600);
    let changed = write_runtime_copy(&root, "1111111111111111", old);
    let added = write_runtime_copy(&root, "2222222222222222", old);
    let nested = write_runtime_copy(&root, "3333333333333333", old);
    let touched = write_runtime_copy(&root, "4444444444444444", old);
    write_runtime_copy(&root, "5555555555555555", Duration::from_secs(1));
    let scan = || {
        scan_storage_cleanup("runtime".into(), sb.roots.clone(), &CancelFlag::new())
            .unwrap()
            .1
    };
    let clean = |snapshot| {
        execute_storage_cleanup(
            snapshot,
            &["codex-runtime".to_string()],
            &DirectRequestLogBackend {
                recording_enabled: false,
            },
        )
    };
    let locked_scan = scan();
    assert!(!root.join(".runtime.lock").exists());
    let lock = crate::launcher::runtime_copy::lock_runtime_cache(&root, Duration::ZERO).unwrap();
    let locked = clean(locked_scan);
    assert_eq!(locked.skipped[0].affected_count, 4);
    assert!(locked.cleaned.is_empty() && locked.failed.is_empty());
    drop(lock);

    let snapshot = scan();
    let file = changed.join("codex.exe");
    let bytes = fs::read(&file).unwrap();
    fs::write(file, vec![b'X'; bytes.len()]).unwrap();
    fs::write(added.join("user.txt"), b"keep").unwrap();
    fs::create_dir(nested.join("empty")).unwrap();
    crate::launcher::runtime_copy::touch_manifest_mtime(&touched);
    let before = snapshot_tree_bytes(&root);
    let result = clean(snapshot);
    assert!(result.cleaned.is_empty() && result.failed.is_empty());
    assert_eq!(result.skipped[0].affected_count, 4);
    assert_eq!(snapshot_tree_bytes(&root), before);
    assert!(nested.join("empty").is_dir());
}

#[test]
fn runtime_cleanup_restores_post_rename_changes_and_reports_an_occupied_destination() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let old = write_runtime_copy(root, "1111111111111111", Duration::from_secs(10));
    let target = tree::collect_tree(root, &old, &CancelFlag::new(), false)
        .ok()
        .unwrap()
        .target;
    let isolated = root.join(".cleanup-test");
    fs::rename(&old, &isolated).unwrap();
    fs::write(isolated.join("new"), b"keep").unwrap();
    let result = executor::delete_isolated_runtime(root, &target, &isolated);
    assert!(result.is_err());
    assert!(!isolated.exists());
    assert_eq!(fs::read(old.join("new")).unwrap(), b"keep");
    assert!(old.join("codex.exe").exists());

    fs::rename(&old, &isolated).unwrap();
    fs::create_dir(&old).unwrap();
    fs::write(old.join("other"), b"occupied").unwrap();
    let outcome = executor::delete_isolated_runtime(root, &target, &isolated).unwrap();
    assert_eq!(outcome.failed_files, 1);
    assert!(outcome.failure.unwrap().contains(".cleanup-test"));
    assert_eq!(fs::read(isolated.join("new")).unwrap(), b"keep");
    assert_eq!(fs::read(old.join("other")).unwrap(), b"occupied");
}

#[test]
fn scenario_runtime_copies_keep_latest_and_clean_stale_versions() {
    let mut sb = TestSandbox::new("0.5.0");
    let runtime_root = sb._temp.path().join("codey-runtime");
    fs::create_dir_all(&runtime_root).unwrap();
    sb.roots.codey_runtime_dir = Some(runtime_root.clone());
    let old = write_runtime_copy(
        &runtime_root,
        "1111111111111111",
        Duration::from_secs(3 * 24 * 3600),
    );
    let latest = write_runtime_copy(&runtime_root, "2222222222222222", Duration::from_secs(1));

    let (report, snapshot) = scan_storage_cleanup(
        "runtime-scan".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .expect("runtime scan succeeds");
    let item = report
        .recommended
        .iter()
        .find(|item| item.id == "codex-runtime")
        .expect("stale runtime copies are listed");
    assert_eq!(item.children.len(), 1);
    assert_eq!(item.children[0].path, old.display().to_string());
    assert_eq!(item.size_bytes, item.children[0].size_bytes);

    let result = execute_storage_cleanup(
        snapshot,
        &["codex-runtime".to_string()],
        &DirectRequestLogBackend {
            recording_enabled: false,
        },
    );
    assert!(result.failed.is_empty());
    assert!(!old.exists());
    assert!(latest.exists());
}

#[test]
fn deleted_session_scans_session_named_cache_paths() {
    let sb = TestSandbox::new("0.5.0");
    let live_id = "01900000-0000-7000-8000-000000000101";
    let deleted_id = "01900000-0000-7000-8000-000000000102";
    fs::write(
        sb.roots.codex_home.join("session_index.jsonl"),
        format!("{{\"id\":\"{live_id}\",\"thread_name\":\"live\"}}\n"),
    )
    .unwrap();
    let paths = [
        format!("generated_images/{deleted_id}/image.png"),
        format!("visualizations/{deleted_id}/chart.json"),
        format!("browser/sessions/{deleted_id}/state.json"),
        format!("worktrees/{deleted_id}/README.md"),
    ];
    for relative in &paths {
        write_aged(
            &sb.roots.codex_home.join(relative),
            b"deleted session cache",
            Duration::from_secs(3 * 24 * 3600),
        );
    }

    let (report, snapshot) = scan_storage_cleanup(
        "deleted-session-cache-scan".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .expect("scan succeeds");
    let item = report
        .recommended
        .iter()
        .find(|item| item.id == "deleted-sessions")
        .expect("deleted session item is listed");
    for child in [
        "deleted-sessions:generated-images",
        "deleted-sessions:visualizations",
        "deleted-sessions:browser-sessions",
    ] {
        assert!(
            item.children.iter().any(|entry| entry.id == child),
            "missing {child}"
        );
    }
    assert!(
        !item
            .children
            .iter()
            .any(|entry| entry.id == "deleted-sessions:session-worktrees")
    );
    let worktrees_item = report
        .manual
        .iter()
        .find(|item| item.id == "deleted-session-worktrees")
        .expect("non-empty deleted session worktrees are listed as manual");
    assert!(
        worktrees_item
            .children
            .iter()
            .any(|entry| entry.id == "deleted-session-worktrees:session-worktrees")
    );

    let result = execute_storage_cleanup(
        snapshot,
        &[
            "deleted-sessions".to_string(),
            "deleted-session-worktrees".to_string(),
        ],
        &DirectRequestLogBackend {
            recording_enabled: false,
        },
    );
    assert!(result.failed.is_empty());
    assert!(
        paths
            .iter()
            .all(|relative| !sb.roots.codex_home.join(relative).exists())
    );
}

// 场景 2：中断导出与活跃传输同时存在，且保留原会话与用户项目文件
#[test]
fn scenario_2_interrupted_and_active_transfers_preserve_sessions_and_user_files() {
    let sb = TestSandbox::new("0.5.0");
    let transfer_dir = sb.roots.codex_home.join("tmp/codey-session-transfers");
    fs::create_dir_all(&transfer_dir).unwrap();

    // 活跃导入传输（刚通过 start_import_transfer 注册）
    let live_import = start_import_transfer(&sb.roots.codex_home).unwrap();
    let live_import_path = transfer_dir.join(format!("import-{}.part", live_import.transfer_id));
    fs::write(&live_import_path, b"in-progress-import").unwrap();

    // 未满 6 小时的近期导出文件
    let recent_export_path = transfer_dir.join(format!("export-{}.part", Uuid::new_v4()));
    fs::write(&recent_export_path, b"recent-export").unwrap();

    // 超过 6 小时且无活跃传输的中断导出文件（必须在 start_import_transfer 之后创建，因为 start_import_transfer 自身会清理旧文件）
    let stale_export_path = transfer_dir.join(format!("export-{}.part", Uuid::new_v4()));
    let stale_payload = b"abandoned-export-over-6-hours-ago";
    fs::write(&stale_export_path, stale_payload).unwrap();
    set_file_age(&stale_export_path, Duration::from_secs(7 * 3600));

    // 原始会话正文与索引
    let session_id = "01900000-0000-7000-8000-000000000022";
    let sessions_dir = sb.roots.codex_home.join("sessions/2026/12/02");
    fs::create_dir_all(&sessions_dir).unwrap();
    let rollout_path = sessions_dir.join(format!("rollout-2026-12-02-{session_id}.jsonl"));
    let rollout_bytes = format!(
        "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{session_id}\",\"cwd\":\"{}\"}}}}\n",
        sb.user_project_dir.display()
    );
    fs::write(&rollout_path, rollout_bytes.as_bytes()).unwrap();
    fs::write(
        sb.roots.codex_home.join("session_index.jsonl"),
        format!("{{\"id\":\"{session_id}\",\"thread_name\":\"Work\",\"updated_at\":\"2026-12-02T00:00:00Z\"}}\n"),
    )
    .unwrap();

    // 用户项目内的 .bak、backup/ 与手动导出文件
    let user_bak = sb.user_project_dir.join("important.bak");
    let user_exported = sb.user_project_dir.join("session-export.json");
    fs::write(&user_bak, b"keep-user-bak").unwrap();
    fs::write(&user_exported, b"keep-user-export").unwrap();

    let (report, snapshot) =
        scan_storage_cleanup("scan-2".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();

    let rec_transfer = report
        .recommended
        .iter()
        .find(|item| item.id == "session-transfers")
        .expect("stale transfer recommended");
    assert!(rec_transfer.default_selected);
    assert_eq!(rec_transfer.count, 1);
    assert_eq!(rec_transfer.size_bytes, stale_payload.len() as u64);

    let prot_transfer = report
        .protected
        .iter()
        .find(|item| item.id == "protected:session-transfers")
        .expect("active transfers protected");
    assert_eq!(prot_transfer.count, 2);
    assert!(!prot_transfer.selectable);

    let exec = execute_storage_cleanup(
        snapshot,
        &["session-transfers".to_string()],
        &DirectRequestLogBackend {
            recording_enabled: false,
        },
    );
    assert_eq!(exec.actual_freed_bytes, stale_payload.len() as u64);
    assert_eq!(exec.cleaned.len(), 1);
    assert!(exec.skipped.is_empty());
    assert!(exec.failed.is_empty());

    assert!(!stale_export_path.exists());
    assert!(live_import_path.exists());
    assert!(recent_export_path.exists());
    assert_eq!(fs::read(&rollout_path).unwrap(), rollout_bytes.as_bytes());
    assert_eq!(fs::read(&user_bak).unwrap(), b"keep-user-bak");
    assert_eq!(fs::read(&user_exported).unwrap(), b"keep-user-export");
}

// 场景 3：旧安装包、待安装包（含授权回退）与可重建页面补丁缓存并存
#[tokio::test]
async fn scenario_3_updates_and_patch_cache_protect_pending_and_allow_rebuild() {
    let mut sb = TestSandbox::new("0.5.0");
    // 模拟管理员授权回退到 v0.3.0：尽管 0.3.0 < 0.5.0，它也必须作为待安装包受保护！
    sb.roots.available_update_version = Some("0.3.0".to_string());

    let v040 = sb.roots.codey_config_dir.join("updates/v0.4.0");
    let v050 = sb.roots.codey_config_dir.join("updates/v0.5.0");
    let v060 = sb.roots.codey_config_dir.join("updates/v0.6.0");
    let v030_rollback = sb.roots.codey_config_dir.join("updates/v0.3.0");
    for dir in [&v040, &v050, &v060, &v030_rollback] {
        fs::create_dir_all(dir).unwrap();
    }

    let old_pkg = v040.join("Codey-0.4.0-x64-setup.exe");
    let old_approval = v040.join("Codey-0.4.0-x64-setup.approval.json");
    let dead_download = v050.join(".Codey-0.5.0.zip.download");
    let live_download = v050.join(".Codey-0.5.0-active.zip.download");
    let future_pkg = v060.join("Codey-0.6.0.zip");
    let rollback_pkg = v030_rollback.join("Codey-0.3.0.zip");

    fs::write(&old_pkg, b"old-installer-binary-040").unwrap();
    fs::write(&old_approval, b"{\"latestVersion\":\"0.4.0\"}").unwrap();
    fs::write(&dead_download, b"interrupted-download").unwrap();
    fs::write(&live_download, b"currently-downloading").unwrap();
    fs::write(&future_pkg, b"pending-upgrade-060").unwrap();
    fs::write(&rollback_pkg, b"pending-rollback-030").unwrap();

    let _dl_guard = crate::commands::mark_update_downloading_for_test(
        &PathBuf::from("/unused"),
        &live_download,
    );

    let patch_dir = sb.roots.codey_state_dir.join("renderer-patch-cache");
    fs::create_dir_all(&patch_dir).unwrap();
    let tag = "fedcba9876543210";
    let cached_js = patch_dir.join(format!("{tag}-1024.aabbccdd.js"));
    let cached_meta = patch_dir.join(format!("{tag}-1024.aabbccdd.js.meta.json"));
    let cached_scan = patch_dir.join(format!("{tag}-asset-scan.json"));
    let inflight_tmp = patch_dir.join(format!(".{tag}-2048.aabbccdd.js.codey-1.tmp"));
    fs::write(&cached_js, b"YmFzZTY0").unwrap();
    fs::write(&cached_meta, b"{\"unchanged\":false,\"length\":8}").unwrap();
    fs::write(&cached_scan, b"{\"candidates\":[]}").unwrap();
    fs::write(&inflight_tmp, b"writing-now").unwrap();

    let (report, snapshot) =
        scan_storage_cleanup("scan-3".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();

    // 验证组内按大小从大到小排序
    assert_eq!(report.recommended.len(), 2);
    assert!(report.recommended[0].size_bytes >= report.recommended[1].size_bytes);
    assert!(report.recommended.iter().all(|item| item.default_selected));

    let expected_update_bytes = (b"old-installer-binary-040".len()
        + b"{\"latestVersion\":\"0.4.0\"}".len()
        + b"interrupted-download".len()) as u64;
    let expected_cache_bytes = (b"YmFzZTY0".len()
        + b"{\"unchanged\":false,\"length\":8}".len()
        + b"{\"candidates\":[]}".len()) as u64;

    let exec = execute_storage_cleanup(
        snapshot,
        &["updates".to_string(), "patch-cache".to_string()],
        &DirectRequestLogBackend {
            recording_enabled: false,
        },
    );
    assert_eq!(
        exec.actual_freed_bytes,
        expected_update_bytes + expected_cache_bytes
    );
    assert!(!old_pkg.exists());
    assert!(!old_approval.exists());
    assert!(!v040.exists(), "空的旧版本目录应一并清理");
    assert!(!dead_download.exists());

    // 待安装包、正在下载包、授权回退包与在途 .tmp 均受保护保留
    assert!(live_download.exists());
    assert!(future_pkg.exists());
    assert!(rollback_pkg.exists());
    assert!(inflight_tmp.exists());

    // 清理后补丁缓存目录可正常重建与读取
    let rebuilt_meta = patch_dir.join(format!("{tag}-9999.11223344.js.meta.json"));
    fs::write(
        &rebuilt_meta,
        b"{\"unchanged\":true,\"status\":0,\"headers\":[],\"length\":0}",
    )
    .unwrap();
    assert!(rebuilt_meta.exists());
}

// 场景 4：同时存在过期启动备份、被引用的启动备份、Codey 滚动备份、孤立会话正文和缺失正文的索引
#[test]
fn scenario_4_startup_backups_lease_reference_and_session_protections() {
    let sb = TestSandbox::new("0.5.0");

    // Codey 自身配置与三份滚动配置备份（绝不能进入清理范围）
    fs::write(sb.roots.codey_config_dir.join("config.json"), b"{}").unwrap();
    for idx in 1..=3 {
        fs::write(
            sb.roots
                .codey_config_dir
                .join(format!("config.json.bak.{idx}")),
            b"{\"rolling\":true}",
        )
        .unwrap();
    }

    // 创建 7 份启动配置备份：1000-1（最旧，但被 codex-lease.json 引用！）、2000-1（第 6 新，唯一可手动清理！）、3000-1..7000-1（最近 5 份保留）
    let backups_root = sb.roots.codey_config_dir.join("codex-backups");
    for ts in [1000u64, 2000, 3000, 4000, 5000, 6000, 7000] {
        let dir = backups_root.join(format!("{ts}-100"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), format!("ts = {ts}\n")).unwrap();
    }
    let referenced_oldest = backups_root.join("1000-100");
    fs::write(
        sb.roots.codey_config_dir.join("codex-lease.json"),
        serde_json::to_vec(&json!({
            "backupDir": referenced_oldest,
            "runtimeHome": sb.roots.codex_home,
        }))
        .unwrap(),
    )
    .unwrap();

    // 磁盘有会话正文（普通 + 归档），索引中没有条目
    let orphan_normal_id = "01900000-0000-7000-8000-000000000041";
    let orphan_archived_id = "01900000-0000-7000-8000-000000000042";
    let normal_dir = sb.roots.codex_home.join("sessions/2026/12/02");
    let archived_dir = sb.roots.codex_home.join("archived_sessions/2026/11/01");
    fs::create_dir_all(&normal_dir).unwrap();
    fs::create_dir_all(&archived_dir).unwrap();
    let orphan_normal_path =
        normal_dir.join(format!("rollout-2026-12-02-{orphan_normal_id}.jsonl"));
    let orphan_archived_path =
        archived_dir.join(format!("rollout-2026-11-01-{orphan_archived_id}.jsonl"));
    fs::write(
        &orphan_normal_path,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{orphan_normal_id}\",\"cwd\":\"/Users/demo/proj-a\"}}}}\n"),
    )
    .unwrap();
    fs::write(
        &orphan_archived_path,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{orphan_archived_id}\",\"cwd\":\"/Users/demo/proj-b\"}}}}\n"),
    )
    .unwrap();

    // 索引中有 2 条记录找不到正文
    fs::write(
        sb.roots.codex_home.join("session_index.jsonl"),
        concat!(
            "{\"id\":\"01900000-0000-7000-8000-000000000091\",\"thread_name\":\"Missing1\",\"updated_at\":\"2026-12-01T00:00:00Z\"}\n",
            "{\"id\":\"01900000-0000-7000-8000-000000000092\",\"thread_name\":\"Missing2\",\"updated_at\":\"2026-12-01T00:00:00Z\"}\n"
        ),
    )
    .unwrap();

    let (report, snapshot) =
        scan_storage_cleanup("scan-4".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();

    // 只有 2000-100 进入需手动选择
    assert_eq!(report.manual.len(), 1);
    let backup_item = &report.manual[0];
    assert_eq!(backup_item.id, "startup-backups");
    assert!(!backup_item.default_selected);
    assert_eq!(backup_item.count, 1);
    assert_eq!(backup_item.children.len(), 1);
    assert_eq!(backup_item.children[0].id, "startup-backup:2000-100");

    // 孤立正文（普通 + 归档）均在 Protected 且提取出项目与会话标识，可查看位置
    let orphans: Vec<_> = report
        .protected
        .iter()
        .filter(|item| item.category == CleanupCategory::OrphanSessionRollout)
        .collect();
    assert_eq!(orphans.len(), 2);
    assert!(orphans.iter().all(|item| !item.selectable));
    assert!(orphans.iter().any(|item| {
        item.session_meta.as_ref().is_some_and(|m| {
            m.session_id == orphan_normal_id
                && m.project.as_deref() == Some("/Users/demo/proj-a")
                && !m.archived
        })
    }));
    assert!(orphans.iter().any(|item| {
        item.session_meta.as_ref().is_some_and(|m| {
            m.session_id == orphan_archived_id
                && m.project.as_deref() == Some("/Users/demo/proj-b")
                && m.archived
        })
    }));
    assert!(snapshot.revealable_paths.contains_key(&orphan_normal_path));
    assert!(
        snapshot
            .revealable_paths
            .contains_key(&orphan_archived_path)
    );

    // 索引缺失正文按条目数显示且不折算成可释放空间
    let idx_item = report
        .protected
        .iter()
        .find(|item| item.category == CleanupCategory::MissingRolloutIndex)
        .expect("missing rollout index item");
    assert_eq!(idx_item.count, 2);
    assert_eq!(idx_item.size_bytes, 0);
    assert!(!idx_item.show_size);

    // 即使调用方恶意把受保护 ID 塞进 selected_item_ids，也绝不会执行删除
    let exec = execute_storage_cleanup(
        snapshot,
        &[
            "startup-backup:2000-100".to_string(),
            "protected:startup-backups".to_string(),
            orphans[0].id.clone(),
        ],
        &DirectRequestLogBackend {
            recording_enabled: false,
        },
    );
    assert_eq!(exec.cleaned.len(), 1);
    assert_eq!(exec.cleaned[0].id, "startup-backup:2000-100");
    assert!(!backups_root.join("2000-100").exists());
    // 恢复引用的 1000-100、最近 5 份 3000..7000、Codey 三份滚动备份及两份孤立会话正文全部完好
    assert!(referenced_oldest.join("config.toml").exists());
    for ts in [3000u64, 4000, 5000, 6000, 7000] {
        assert!(backups_root.join(format!("{ts}-100/config.toml")).exists());
    }
    for idx in 1..=3 {
        assert!(
            sb.roots
                .codey_config_dir
                .join(format!("config.json.bak.{idx}"))
                .exists()
        );
    }
    assert!(orphan_normal_path.exists());
    assert!(orphan_archived_path.exists());
}

// 场景 5：单独清空某插件日志或全部本地请求日志，清理后插件可继续写日志、请求日志采集开关保持一致
#[tokio::test]
async fn scenario_5_plugin_logs_and_all_request_logs_preserve_recording_state() {
    let sb = TestSandbox::new("0.5.0");

    // 准备两个原生插件 alpha 与 beta
    let plugins_root = sb.roots.codey_state_dir.join("codey-plugins");
    fs::create_dir_all(plugins_root.join("installed")).unwrap();
    fs::write(
        plugins_root.join("state.json"),
        serde_json::to_vec(&json!({
            "plugins": {
                "alpha": {
                    "manifest": {
                        "id": "alpha",
                        "name": "Alpha 插件",
                        "version": "1.0.0",
                        "sdkVersion": "0.1.0",
                        "capabilities": [],
                        "artifacts": {}
                    },
                    "enabled": true,
                    "directory": "versions/1.0.0"
                },
                "beta": {
                    "manifest": {
                        "id": "beta",
                        "name": "Beta 插件",
                        "version": "1.0.0",
                        "sdkVersion": "0.1.0",
                        "capabilities": [],
                        "artifacts": {}
                    },
                    "enabled": true,
                    "directory": "versions/1.0.0"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    for (id, text) in [
        ("alpha", &b"alpha-log-entry\n"[..]),
        ("beta", &b"beta-longer-log-entry\n"[..]),
    ] {
        let pdir = plugins_root.join("installed").join(id);
        fs::create_dir_all(pdir.join("logs")).unwrap();
        fs::create_dir_all(pdir.join("data")).unwrap();
        fs::write(pdir.join("config.json"), b"{\"keep\":true}").unwrap();
        fs::write(pdir.join("data/state.db"), b"plugin-data").unwrap();
        fs::write(pdir.join("logs/host.log"), text).unwrap();
        fs::write(pdir.join("logs/plugin.log.1"), text).unwrap();
    }

    // 启动真实的请求日志采集器（开启状态）并写入初始文件
    let controller = RouteRequestLogController::with_root(sb.roots.codey_state_dir.clone());
    let log_cfg = RouteRequestLogConfig {
        enabled: true,
        sample_rate_per_million: 1_000_000,
        ..RouteRequestLogConfig::default()
    };
    controller.reconfigure(&log_cfg).await.unwrap();
    assert!(controller.health().await.active);
    fs::write(
        sb.roots.codey_state_dir.join("route-requests.ndjson"),
        b"{\"requestId\":\"req-1\"}\n",
    )
    .unwrap();

    // 第 1 步：只清空 Alpha 插件日志
    let (report1, snapshot1) =
        scan_storage_cleanup("scan-5a".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();
    let req_item = report1
        .manual
        .iter()
        .find(|item| item.id == "request-logs")
        .expect("request logs item present");
    assert_eq!(req_item.title, "全部本地请求日志");
    assert!(req_item.impact.contains("历史用量、速度和错误统计一并清空"));

    let exec1 = execute_storage_cleanup(
        snapshot1,
        &["plugin-logs:alpha".to_string()],
        &DirectRequestLogBackend {
            recording_enabled: true,
        },
    );
    assert_eq!(exec1.cleaned.len(), 1);
    assert_eq!(
        exec1.actual_freed_bytes,
        (b"alpha-log-entry\n".len() * 2) as u64
    );

    // Alpha 配置与数据保留，且可继续追加新日志；Beta 与请求日志未受影响
    let alpha_dir = plugins_root.join("installed/alpha");
    assert_eq!(
        fs::read(alpha_dir.join("config.json")).unwrap(),
        b"{\"keep\":true}"
    );
    assert_eq!(
        fs::read(alpha_dir.join("data/state.db")).unwrap(),
        b"plugin-data"
    );
    assert_eq!(
        fs::metadata(alpha_dir.join("logs/host.log")).unwrap().len(),
        0
    );
    codey_plugin_sdk::append_log(
        &alpha_dir.join("logs"),
        "plugin.log",
        "fresh line after clear",
    )
    .unwrap();
    assert!(
        fs::metadata(alpha_dir.join("logs/plugin.log"))
            .unwrap()
            .len()
            > 0
    );
    assert!(
        fs::metadata(plugins_root.join("installed/beta/logs/host.log"))
            .unwrap()
            .len()
            > 0
    );
    assert!(
        sb.roots
            .codey_state_dir
            .join("route-requests.ndjson")
            .exists()
    );

    // 第 2 步：单独清理「全部本地请求日志」，验证采集停止 -> 删除 -> 按原开启设置自动恢复采集
    let (_report2, snapshot2) =
        scan_storage_cleanup("scan-5b".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();
    let clear_res = controller.clear().await;
    assert_eq!(clear_res.status, "ok");
    assert!(clear_res.recording_enabled);
    assert!(clear_res.recording_active);
    assert!(clear_res.recording_restarted);

    let exec2 = execute_storage_cleanup(
        snapshot2,
        &["request-logs".to_string()],
        &PrecomputedBackend(clear_res),
    );
    assert_eq!(exec2.cleaned.len(), 1);
    assert!(exec2.actual_freed_bytes > 0);
    assert_eq!(
        fs::metadata(sb.roots.codey_state_dir.join("route-requests.ndjson"))
            .map(|meta| meta.len())
            .unwrap_or(0),
        0,
        "恢复采集后新建的调试日志文件应为空，旧请求记录已彻底清空"
    );
    let health_after = controller.health().await;
    assert!(health_after.enabled);
    assert!(
        health_after.active,
        "清理前采集开启时，清理后采集开关与运行态必须保持一致"
    );

    // 紧接着重新扫描：空的已重启采集库不应重复出现在待清理列表中
    let (report3, _) =
        scan_storage_cleanup("scan-5c".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();
    assert!(
        report3.manual.iter().all(|item| item.id != "request-logs"),
        "刚清空且无新记录的活跃请求日志库不应重复展示为待清理"
    );

    controller.stop().await;
}

// 场景 6：扫描后文件被替换、重新占用、替换为外部符号链接，核对跳过与再次扫描幂等性
#[test]
fn scenario_6_toctou_replacement_relock_symlink_escape_and_rescan_idempotency() {
    let sb = TestSandbox::new("0.5.0");
    let outside = tempfile::tempdir().unwrap();
    let outside_secret = outside.path().join("secret.txt");
    fs::write(&outside_secret, b"MUST_NEVER_BE_DELETED").unwrap();

    let patch_dir = sb.roots.codey_state_dir.join("renderer-patch-cache");
    fs::create_dir_all(&patch_dir).unwrap();
    let tag = "abcdef0123456789";
    let file_keep_unchanged = patch_dir.join(format!("{tag}-100.11111111.js"));
    let file_replaced = patch_dir.join(format!("{tag}-200.22222222.js"));
    let file_turned_symlink = patch_dir.join(format!("{tag}-300.33333333.js"));

    let clean_bytes = b"unchanged-cache-entry";
    fs::write(&file_keep_unchanged, clean_bytes).unwrap();
    fs::write(&file_replaced, b"original-before-scan").unwrap();
    fs::write(&file_turned_symlink, b"original-before-symlink").unwrap();

    // 插件 gamma 日志在扫描时空闲，在执行前被加锁占用
    let gamma_logs = sb
        .roots
        .codey_state_dir
        .join("codey-plugins/installed/gamma/logs");
    fs::create_dir_all(&gamma_logs).unwrap();
    fs::write(gamma_logs.join("plugin.log"), b"gamma-history").unwrap();

    let (_report, snapshot) =
        scan_storage_cleanup("scan-6".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();

    // 扫描完成后模拟并发变化：
    // (a) 文件内容被替换
    fs::write(&file_replaced, b"modified-after-scan-longer-payload").unwrap();

    // (b) 缓存文件被替换为指向受管理目录外部的符号链接（Unix）
    #[cfg(unix)]
    {
        fs::remove_file(&file_turned_symlink).unwrap();
        std::os::unix::fs::symlink(&outside_secret, &file_turned_symlink).unwrap();
    }
    #[cfg(not(unix))]
    {
        fs::write(&file_turned_symlink, b"changed-on-non-unix").unwrap();
    }

    // (c) 插件日志锁被进程持有
    let lock_file = File::create(gamma_logs.join("plugin.log.lock")).unwrap();
    lock_file.lock().unwrap();

    // (d) 扫描后新产生的文件（不在快照内，必须留到下次扫描）
    let newly_created = patch_dir.join(format!("{tag}-400.44444444.js"));
    fs::write(&newly_created, b"created-after-scan").unwrap();

    let exec = execute_storage_cleanup(
        snapshot,
        &["patch-cache".to_string(), "plugin-logs:gamma".to_string()],
        &DirectRequestLogBackend {
            recording_enabled: false,
        },
    );

    // 仅 file_keep_unchanged 被清理，实际释放大小精确等于它的大小
    assert_eq!(exec.actual_freed_bytes, clean_bytes.len() as u64);
    assert_eq!(exec.cleaned.len(), 1);
    assert_eq!(exec.cleaned[0].affected_count, 1);
    assert!(!file_keep_unchanged.exists());

    // 变化项、符号链接项和加锁插件日志全部进入 skipped，外部文件与新文件完好无损
    assert_eq!(exec.skipped.len(), 2);
    assert!(exec.failed.is_empty());
    assert_eq!(fs::read(&outside_secret).unwrap(), b"MUST_NEVER_BE_DELETED");
    assert!(file_replaced.exists());
    assert!(newly_created.exists());
    assert_eq!(
        fs::read(gamma_logs.join("plugin.log")).unwrap(),
        b"gamma-history"
    );

    let _ = lock_file.unlock();
    drop(lock_file);

    // 再次扫描不会重复累计已删除的 file_keep_unchanged，但会发现残留与新增的缓存文件
    let (rescan_report, _) = scan_storage_cleanup(
        "scan-6-rescan".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    let patch_after = rescan_report
        .recommended
        .iter()
        .find(|item| item.id == "patch-cache")
        .unwrap();
    let expected_remaining =
        (b"modified-after-scan-longer-payload".len() + b"created-after-scan".len()) as u64;
    #[cfg(not(unix))]
    let expected_remaining = expected_remaining + fs::metadata(&file_turned_symlink).unwrap().len();
    assert_eq!(patch_after.size_bytes, expected_remaining);
}

#[cfg(unix)]
#[test]
fn permission_denied_scope_is_reported_without_blocking_other_directories() {
    use std::os::unix::fs::PermissionsExt;

    // root 用户下 chmod 000 仍可读目录，仅在普通用户权限下断言权限拒绝提示
    if unsafe { libc::geteuid() } == 0 {
        return;
    }

    let sb = TestSandbox::new("0.5.0");
    let updates_dir = sb.roots.codey_config_dir.join("updates");
    fs::create_dir_all(&updates_dir).unwrap();
    fs::set_permissions(&updates_dir, fs::Permissions::from_mode(0o000)).unwrap();

    let patch_dir = sb.roots.codey_state_dir.join("renderer-patch-cache");
    fs::create_dir_all(&patch_dir).unwrap();
    fs::write(
        patch_dir.join("0123456789abcdef-100.abcdef12.js"),
        b"cache-ok",
    )
    .unwrap();

    let result = scan_storage_cleanup(
        "scan-perm".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    );
    // 先恢复权限以保证 TempDir 正常清理
    fs::set_permissions(&updates_dir, fs::Permissions::from_mode(0o700)).unwrap();

    let (report, _) = result.expect("scan continues despite inaccessible updates dir");
    assert_eq!(report.unscanned_scopes.len(), 1);
    assert!(report.unscanned_scopes[0].reason.contains("权限"));
    assert_eq!(report.recommended.len(), 1);
    assert_eq!(report.recommended[0].id, "patch-cache");
}

fn write_aged(path: &Path, bytes: &[u8], age: Duration) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
    set_file_age(path, age);
}

const LEGACY_AGE: Duration = Duration::from_secs(45 * 24 * 3600);

// 旧版本遗留数据、诊断日志副本与 Codex 缓存：按归属与空闲时长分类，删除时逐文件复核指纹
#[test]
fn legacy_residues_rotated_logs_and_codex_caches_are_classified_and_rechecked() {
    let sb = TestSandbox::new("0.5.0");
    let config = &sb.roots.codey_config_dir;
    let codex = &sb.roots.codex_home;
    let state = &sb.roots.codey_state_dir;

    let session_backups = config.join("session-backups");
    write_aged(
        &session_backups.join("1-a.json"),
        b"old-session-backup",
        LEGACY_AGE,
    );
    write_aged(
        &session_backups.join("nested/2-b.json"),
        b"nested-backup",
        LEGACY_AGE,
    );
    let legacy_sync = codex.join("backups_state/provider-sync/20260905055047");
    write_aged(
        &legacy_sync.join("metadata.json"),
        br#"{"version":1,"namespace":"provider-sync","managedBy":"Codey provider sync"}"#,
        LEGACY_AGE,
    );
    write_aged(
        &legacy_sync.join("db/state_5.sqlite"),
        b"legacy-db-copy",
        LEGACY_AGE,
    );
    let managed_sync = codex.join("backups_state/provider-sync/1788407633237");
    write_aged(
        &managed_sync.join("metadata.json"),
        br#"{"version":1,"namespace":"codey-provider-sync-session-index-cleanup","managedBy":"Codey session index cleanup"}"#,
        LEGACY_AGE,
    );
    let recent_legacy = codex.join("codey-main/main.cjs");
    write_aged(&recent_legacy, b"still-written", Duration::from_secs(60));
    let codex_cache = codex.join("cache/codex_apps_tools/catalog.json");
    write_aged(&codex_cache, b"remote-catalog", Duration::from_secs(60));
    let generated_image_cache = codex.join("generated_images/old-output.png");
    write_aged(
        &generated_image_cache,
        b"old-generated-image",
        Duration::from_secs(8 * 24 * 3600),
    );
    let visualization_cache = codex.join("visualizations/old-chart.json");
    write_aged(
        &visualization_cache,
        b"old-visualization",
        Duration::from_secs(8 * 24 * 3600),
    );
    write_aged(
        &state.join("codey.log"),
        b"current-log",
        Duration::from_secs(1),
    );
    write_aged(
        &state.join("codey.log.1"),
        b"rotated-log",
        Duration::from_secs(3600),
    );

    let progress = ScanProgress::default();
    let (report, snapshot) = scan_storage_cleanup_with_progress(
        "scan-legacy".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
        &progress,
    )
    .unwrap();
    let progress = progress.snapshot();
    assert_eq!(progress.completed, progress.total);
    assert!(progress.running.is_empty());

    let legacy = report
        .recommended
        .iter()
        .find(|item| item.id == "legacy-residues")
        .expect("legacy residues are recommended");
    assert!(legacy.default_selected);
    let child_ids: Vec<_> = legacy
        .children
        .iter()
        .map(|child| child.id.as_str())
        .collect();
    assert!(child_ids.contains(&"legacy-residues:session-backups"));
    assert!(child_ids.contains(&"legacy-residues:provider-sync-db"));
    assert!(
        !legacy
            .paths
            .iter()
            .any(|detail| detail.path.contains("1788407633237"))
    );
    assert!(report.protected.iter().any(|item| {
        item.id == "protected:legacy-residues"
            && item
                .paths
                .iter()
                .any(|detail| detail.path.contains("codey-main"))
    }));

    let codex_caches = report
        .manual
        .iter()
        .find(|item| item.id == "codex-caches")
        .unwrap();
    assert!(
        codex_caches
            .children
            .iter()
            .any(|child| child.id == "codex-caches:generated-images")
    );
    assert!(
        codex_caches
            .children
            .iter()
            .any(|child| child.id == "codex-caches:visualizations")
    );

    let rotated = report
        .manual
        .iter()
        .find(|item| item.id == "rotated-logs")
        .unwrap();
    assert!(!rotated.default_selected);
    assert_eq!(rotated.size_bytes, b"rotated-log".len() as u64);
    assert!(report.manual.iter().any(|item| item.id == "codex-caches"));

    let codex_overview = report
        .overview
        .iter()
        .find(|root| root.id == "codex-home")
        .unwrap();
    let backups_entry = codex_overview
        .entries
        .iter()
        .find(|entry| entry.name == "backups_state")
        .unwrap();
    assert!(backups_entry.cleanable_bytes > 0);
    assert!(backups_entry.cleanable_bytes < backups_entry.size_bytes);
    assert!(
        snapshot
            .revealable_paths
            .contains_key(&PathBuf::from(&backups_entry.path))
    );

    // 扫描后修改一个文件、新增一个文件：两者都必须保留
    fs::write(
        session_backups.join("nested/2-b.json"),
        b"changed-after-scan",
    )
    .unwrap();
    fs::write(session_backups.join("3-new.json"), b"created-after-scan").unwrap();

    let exec = execute_storage_cleanup(
        snapshot,
        &["legacy-residues".to_string(), "rotated-logs".to_string()],
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
    );
    assert!(!session_backups.join("1-a.json").exists());
    assert!(session_backups.join("nested/2-b.json").exists());
    assert!(session_backups.join("3-new.json").exists());
    assert!(!legacy_sync.exists());
    assert!(managed_sync.join("metadata.json").exists());
    assert!(recent_legacy.exists());
    assert!(codex_cache.exists());
    assert!(state.join("codey.log").exists());
    assert!(!state.join("codey.log.1").exists());
    assert!(
        exec.skipped
            .iter()
            .any(|item| item.id == "legacy-residues:session-backups:skipped")
    );
    assert!(exec.failed.is_empty());
    assert!(exec.actual_freed_bytes >= (b"old-session-backup".len() + b"rotated-log".len()) as u64);
}

#[cfg(unix)]
#[test]
fn legacy_directory_containing_symlink_is_protected_and_never_followed() {
    let sb = TestSandbox::new("0.5.0");
    let outside = sb.user_project_dir.join("precious.txt");
    fs::write(&outside, b"user data").unwrap();
    let legacy = sb.roots.codey_config_dir.join("session-backups");
    write_aged(&legacy.join("1-a.json"), b"old", LEGACY_AGE);
    std::os::unix::fs::symlink(&sb.user_project_dir, legacy.join("escape")).unwrap();

    let (report, _) = scan_storage_cleanup(
        "scan-link".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    assert!(
        !report
            .recommended
            .iter()
            .any(|item| item.id == "legacy-residues")
    );
    assert!(
        report
            .protected
            .iter()
            .any(|item| item.id == "protected:legacy-residues")
    );
    assert!(outside.exists());
}

const LIVE_ID: &str = "01a00000-0000-7000-8000-00000000000a";
const DELETED_ID: &str = "01a00000-0000-7000-8000-00000000000b";
const ROLLOUT_ONLY_ID: &str = "01a00000-0000-7000-8000-00000000000c";
const INDEXED_ID: &str = "01a00000-0000-7000-8000-00000000000d";

fn history_rows(db: &Path, id: &str) -> i64 {
    rusqlite::Connection::open(db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM thread_items WHERE thread_id = ?1",
            [id],
            |row| row.get(0),
        )
        .unwrap()
}

// 已删除会话的线程历史与数据库空闲页：只删除任何来源都找不到的会话，回收后数据库完整
#[test]
fn deleted_session_history_is_removed_and_database_space_reclaimed() {
    let sb = TestSandbox::new("0.5.0");
    let codex = &sb.roots.codex_home;
    let state = rusqlite::Connection::open(codex.join("state_5.sqlite")).unwrap();
    state
        .execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT);")
        .unwrap();
    state
        .execute("INSERT INTO threads VALUES (?1, '')", [LIVE_ID])
        .unwrap();
    drop(state);
    let rollout = codex.join(format!(
        "sessions/2026/01/01/rollout-2026-01-01T00-00-00-{ROLLOUT_ONLY_ID}.jsonl.zst"
    ));
    fs::create_dir_all(rollout.parent().unwrap()).unwrap();
    fs::write(&rollout, b"zst").unwrap();
    fs::write(
        codex.join("session_index.jsonl"),
        format!("{{\"id\":\"{INDEXED_ID}\",\"thread_name\":\"kept\"}}\n"),
    )
    .unwrap();

    let db = codex.join("thread_history_1.sqlite");
    let history = rusqlite::Connection::open(&db).unwrap();
    history
        .execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL;\
             CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, item_json TEXT);\
             CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT);",
        )
        .unwrap();
    let payload = "x".repeat(4096);
    let filler = "01a00000-0000-7000-8000-0000000000ff";
    for id in [LIVE_ID, DELETED_ID, ROLLOUT_ONLY_ID, INDEXED_ID, filler] {
        let rows = if id == DELETED_ID || id == filler {
            1500
        } else {
            20
        };
        for n in 0..rows {
            history
                .execute(
                    "INSERT INTO thread_items VALUES (?1, 't', ?2, ?3)",
                    rusqlite::params![id, n.to_string(), payload],
                )
                .unwrap();
        }
        history
            .execute("INSERT INTO thread_turns VALUES (?1, 't')", [id])
            .unwrap();
    }
    // 先删掉一批记录，制造超过阈值的空闲页
    history
        .execute("DELETE FROM thread_items WHERE thread_id = ?1", [filler])
        .unwrap();
    history
        .execute("DELETE FROM thread_turns WHERE thread_id = ?1", [filler])
        .unwrap();
    history
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(history);

    let models = codex.join("codey-session-models");
    write_aged(
        &models.join(format!("{DELETED_ID}.json")),
        b"{}",
        Duration::from_secs(3 * 86400),
    );
    write_aged(
        &models.join(format!("{LIVE_ID}.json")),
        b"{}",
        Duration::from_secs(3 * 86400),
    );

    let before = fs::metadata(&db).unwrap().len();
    let (report, snapshot) = scan_storage_cleanup(
        "scan-deleted".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    let deleted = report
        .recommended
        .iter()
        .find(|item| item.id == "deleted-sessions")
        .expect("deleted session data is recommended");
    let history_child = deleted
        .children
        .iter()
        .find(|child| child.id == "deleted-sessions:history:thread_history_1.sqlite")
        .unwrap();
    assert_eq!(history_child.count, 1);
    assert!(history_child.size_bytes >= 1500 * 4096);
    assert!(
        deleted
            .children
            .iter()
            .any(|child| child.id == "deleted-sessions:session-models" && child.count == 1)
    );
    assert!(report.recommended.iter().any(|item| {
        item.id == "database-space"
            && item
                .children
                .iter()
                .any(|child| child.id == "database-space:thread_history_1.sqlite")
    }));

    let exec = execute_storage_cleanup(
        snapshot,
        &[
            "deleted-sessions:history:thread_history_1.sqlite".to_string(),
            "deleted-sessions:session-models".to_string(),
            "database-space:thread_history_1.sqlite".to_string(),
        ],
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
    );
    assert!(exec.failed.is_empty());
    assert_eq!(history_rows(&db, DELETED_ID), 0);
    for id in [LIVE_ID, ROLLOUT_ONLY_ID, INDEXED_ID] {
        assert_eq!(history_rows(&db, id), 20, "现存会话 {id} 的历史必须保留");
    }
    assert!(fs::metadata(&db).unwrap().len() < before / 2);
    let check: String = rusqlite::Connection::open(&db)
        .unwrap()
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    assert!(!models.join(format!("{DELETED_ID}.json")).exists());
    assert!(models.join(format!("{LIVE_ID}.json")).exists());
    assert!(exec.actual_freed_bytes >= 1500 * 4096);
}

// Codex 命令别名目录：锁仍被占用的保留，已退出进程的目录只删除链接本身
#[cfg(unix)]
#[test]
fn codex_alias_dirs_respect_process_locks_and_never_follow_links() {
    let sb = TestSandbox::new("0.5.0");
    let target = sb.user_project_dir.join("codex-binary");
    fs::write(&target, b"binary").unwrap();
    let arg0 = sb.roots.codex_home.join("tmp/arg0");
    let exited = arg0.join("codex-arg0Exited");
    let running = arg0.join("codex-arg0Running");
    for dir in [&exited, &running] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(".lock"), b"").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("apply_patch")).unwrap();
    }
    let held = OpenOptions::new()
        .read(true)
        .write(true)
        .open(running.join(".lock"))
        .unwrap();
    held.lock().unwrap();

    let (report, snapshot) = scan_storage_cleanup(
        "scan-arg0".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    let temp = report
        .recommended
        .iter()
        .find(|item| item.id == "codex-temp")
        .unwrap();
    let alias = temp
        .children
        .iter()
        .find(|child| child.id == "codex-temp:arg0")
        .unwrap();
    assert_eq!(alias.count, 1);

    let exec = execute_storage_cleanup(
        snapshot,
        &["codex-temp".to_string()],
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
    );
    assert!(exec.failed.is_empty());
    assert!(!exited.exists());
    assert!(running.join("apply_patch").exists());
    assert_eq!(fs::read(&target).unwrap(), b"binary");
    held.unlock().unwrap();
}

// 受保护条目的手动删除：未二次确认时忽略；确认后只删除可强制删除的部分，引用中的备份和已登记会话保留
#[test]
fn protected_items_can_be_force_deleted_only_with_confirmation() {
    let sb = TestSandbox::new("0.5.0");
    let backups_root = sb.roots.codey_config_dir.join("codex-backups");
    for ts in [1000u64, 3000, 4000, 5000, 6000, 7000] {
        let dir = backups_root.join(format!("{ts}-100"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), format!("ts = {ts}\n")).unwrap();
    }
    let referenced = backups_root.join("1000-100");
    fs::write(
        sb.roots.codey_config_dir.join("codex-lease.json"),
        serde_json::to_vec(&json!({ "backupDir": referenced, "runtimeHome": sb.roots.codex_home }))
            .unwrap(),
    )
    .unwrap();

    let free_id = "01900000-0000-7000-8000-000000000051";
    let registered_id = "01900000-0000-7000-8000-000000000052";
    let sessions = sb.roots.codex_home.join("sessions/2026/12/02");
    fs::create_dir_all(&sessions).unwrap();
    let free_rollout = sessions.join(format!("rollout-2026-12-02-{free_id}.jsonl"));
    let registered_rollout = sessions.join(format!("rollout-2026-12-02-{registered_id}.jsonl"));
    for (path, id) in [
        (&free_rollout, free_id),
        (&registered_rollout, registered_id),
    ] {
        fs::write(
            path,
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n"),
        )
        .unwrap();
    }
    let state = rusqlite::Connection::open(sb.roots.codex_home.join("state_5.sqlite")).unwrap();
    state
        .execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY);")
        .unwrap();
    state
        .execute("INSERT INTO threads VALUES (?1)", [registered_id])
        .unwrap();
    drop(state);

    let backend = PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused"));
    let (report, snapshot) = scan_storage_cleanup(
        "scan-force-1".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    let backups = report
        .protected
        .iter()
        .find(|item| item.id == "protected:startup-backups")
        .unwrap();
    assert!(backups.overridable);
    assert!(
        backups
            .paths
            .iter()
            .any(|detail| detail.locked && detail.path.contains("1000-100"))
    );
    let free_item = report
        .protected
        .iter()
        .find(|item| {
            item.session_meta
                .as_ref()
                .is_some_and(|m| m.session_id == free_id)
        })
        .unwrap();
    assert!(free_item.overridable);
    // 已登记到 Codex 会话表的正文不是孤立正文，不会出现在可删除范围内
    assert!(!report.protected.iter().any(|item| {
        item.session_meta
            .as_ref()
            .is_some_and(|m| m.session_id == registered_id)
    }));
    let ids = vec![backups.id.clone(), free_item.id.clone()];

    // 未二次确认：受保护条目一律忽略
    let exec = execute_storage_cleanup(snapshot, &ids, &backend);
    assert!(exec.cleaned.is_empty());
    assert!(backups_root.join("7000-100").exists());
    assert!(free_rollout.exists());

    let (_, snapshot) = scan_storage_cleanup(
        "scan-force-2".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    let exec = execute_storage_cleanup_with_options(snapshot, &ids, &backend, true);
    assert!(exec.failed.is_empty());
    for ts in [3000u64, 4000, 5000, 6000, 7000] {
        assert!(!backups_root.join(format!("{ts}-100")).exists());
    }
    assert!(
        referenced.join("config.toml").exists(),
        "恢复流程引用的备份必须保留"
    );
    assert!(!free_rollout.exists());
    assert!(
        registered_rollout.exists(),
        "已登记到 Codex 的会话正文必须保留"
    );
}

// Codex 分页历史会把同一会话续写到 `<会话ID>_<分段ID>` 文件：所属会话已登记时不是孤立正文
#[test]
fn history_segments_of_registered_sessions_are_not_flagged_as_orphans() {
    let sb = TestSandbox::new("0.5.0");
    let parent = "01a1cf3e-942e-76f0-962b-1230fbcdb821";
    let segment = "01a1f7b8-a83f-7462-93c9-d58ac785d38e";
    let lonely = "01a1f7b8-a83f-7462-93c9-d58ac785d39f";
    fs::write(
        sb.roots.codex_home.join("session_index.jsonl"),
        format!("{{\"id\":\"{parent}\",\"thread_name\":\"kept\"}}\n"),
    )
    .unwrap();
    let dir = sb.roots.codex_home.join("sessions/2026/11/20");
    fs::create_dir_all(&dir).unwrap();
    let segment_file = dir.join(format!(
        "rollout-2026-11-20T14-50-36-{parent}_{segment}.jsonl"
    ));
    fs::write(
        &segment_file,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{parent}\",\"cwd\":\"/p\"}}}}\n"
        ),
    )
    .unwrap();
    let lonely_file = dir.join(format!("rollout-2026-11-20T15-00-00-{lonely}.jsonl"));
    // 恢复副本的文件名与正文 ID 不同，带完整指令的首行会超过 64 KiB。
    fs::write(
        dir.join(format!("rollout-{segment}_backup.jsonl")),
        json!({"type":"session_meta","payload":{"id":parent,"base_instructions":{"text":"a".repeat(75_000)}}}).to_string(),
    )
    .unwrap();
    fs::write(
        &lonely_file,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{lonely}\",\"cwd\":\"/p\"}}}}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"user_message\",\"message\":\"帮我  整理\\n发布日志\"}}}}\n"
        ),
    )
    .unwrap();

    let (report, _) = scan_storage_cleanup(
        "scan-segments".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    let orphans: Vec<_> = report
        .protected
        .iter()
        .filter(|item| item.category == CleanupCategory::OrphanSessionRollout)
        .collect();
    assert_eq!(orphans.len(), 1, "只有真正未登记的会话正文需要核对");
    let meta = orphans[0].session_meta.as_ref().unwrap();
    assert_eq!(meta.session_id, lonely);
    assert_eq!(meta.preview.as_deref(), Some("帮我 整理 发布日志"));
    assert!(orphans[0].title.contains("帮我 整理 发布日志"));
    // 超过读取上限时不能把截断的元数据当成没有登记。
    fs::write(
        dir.join(format!("rollout-{segment}_backup.jsonl")),
        json!({"type":"session_meta","payload":{"id":parent,"base_instructions":{"text":"a".repeat(1_100_000)}}}).to_string(),
    )
    .unwrap();
    let (report, _) =
        scan_storage_cleanup("long-header".into(), sb.roots.clone(), &CancelFlag::new()).unwrap();
    assert!(
        report
            .unscanned_scopes
            .iter()
            .any(|scope| scope.path.contains(segment) && scope.reason.contains("1 MiB"))
    );
    assert_eq!(
        report
            .protected
            .iter()
            .filter(|item| item.category == CleanupCategory::OrphanSessionRollout)
            .map(|item| item.session_meta.as_ref().unwrap().session_id.as_str())
            .collect::<Vec<_>>(),
        [lonely],
        "跳过无法核对的文件，仍能识别其他未登记的会话"
    );
}

// 僵尸会话、孤立子代理、废弃 sqlite/state_5.sqlite、auto_vacuum=0 数据库空闲页与孤立附件/空工作树清理
#[test]
fn zombie_state_threads_orphan_subagents_and_auto_vacuum_zero_are_reclaimed() {
    let sb = TestSandbox::new("0.5.0");
    let codex = &sb.roots.codex_home;
    let now_secs = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let old_ts = now_secs - 7 * 24 * 3600;
    let recent_ts = now_secs - 3600;

    let live_rollout_id = "01b00000-0000-7000-8000-000000000001";
    let live_subagent_id = "01b00000-0000-7000-8000-000000000002";
    let indexed_only_id = "01b00000-0000-7000-8000-000000000003";
    let fresh_id = "01b00000-0000-7000-8000-000000000004";
    let zombie_parent_id = "01b00000-0000-7000-8000-000000000011";
    let zombie_child_id = "01b00000-0000-7000-8000-000000000012";
    let orphan_subagent_id = "01b00000-0000-7000-8000-000000000013";
    let legacy_db_zombie_id = "01b00000-0000-7000-8000-000000000014";
    let vanished_parent_id = "01b00000-0000-7000-8000-000000000099";

    let live_rollout_path = codex.join(format!(
        "sessions/2026/11/01/rollout-2026-11-01-{live_rollout_id}.jsonl"
    ));
    fs::create_dir_all(live_rollout_path.parent().unwrap()).unwrap();
    fs::write(&live_rollout_path, b"{\"type\":\"session_meta\"}\n").unwrap();
    fs::write(
        codex.join("session_index.jsonl"),
        format!("{{\"id\":\"{indexed_only_id}\",\"thread_name\":\"indexed\"}}\n"),
    )
    .unwrap();

    let missing_path = codex.join("sessions/2026/01/01/missing-rollout.jsonl");
    let state_db = codex.join("state_5.sqlite");
    let state = rusqlite::Connection::open(&state_db).unwrap();
    state
        .execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL;\
             CREATE TABLE threads (\
               id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, updated_at INTEGER NOT NULL,\
               source TEXT NOT NULL, preview TEXT NOT NULL DEFAULT '', first_user_message TEXT NOT NULL DEFAULT ''\
             );\
             CREATE TABLE thread_spawn_edges (\
               parent_thread_id TEXT NOT NULL, child_thread_id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL\
             );\
             CREATE TABLE thread_dynamic_tools (\
               thread_id TEXT NOT NULL, position INTEGER NOT NULL, name TEXT NOT NULL,\
               PRIMARY KEY(thread_id, position),\
               FOREIGN KEY(thread_id) REFERENCES threads(id) ON DELETE CASCADE\
             );\
             CREATE TABLE thread_read_receipts (thread_id TEXT PRIMARY KEY NOT NULL, revision TEXT NOT NULL);",
        )
        .unwrap();

    let live_sub_src = format!(
        "{{\"subagent\":{{\"thread_spawn\":{{\"parent_thread_id\":\"{live_rollout_id}\"}}}}}}"
    );
    let zombie_sub_src = format!(
        "{{\"subagent\":{{\"thread_spawn\":{{\"parent_thread_id\":\"{zombie_parent_id}\"}}}}}}"
    );
    let orphan_sub_src = format!(
        "{{\"subagent\":{{\"thread_spawn\":{{\"parent_thread_id\":\"{vanished_parent_id}\"}}}}}}"
    );
    for (id, rp, ts, src) in [
        (
            live_rollout_id,
            live_rollout_path.to_string_lossy().into_owned(),
            old_ts,
            "vscode".to_string(),
        ),
        (
            live_subagent_id,
            missing_path.to_string_lossy().into_owned(),
            old_ts,
            live_sub_src,
        ),
        (
            indexed_only_id,
            missing_path.to_string_lossy().into_owned(),
            old_ts,
            "vscode".to_string(),
        ),
        (
            fresh_id,
            missing_path.to_string_lossy().into_owned(),
            recent_ts,
            "vscode".to_string(),
        ),
        (
            zombie_parent_id,
            missing_path.to_string_lossy().into_owned(),
            old_ts,
            "vscode".to_string(),
        ),
        (
            zombie_child_id,
            missing_path.to_string_lossy().into_owned(),
            old_ts,
            zombie_sub_src,
        ),
        (
            orphan_subagent_id,
            missing_path.to_string_lossy().into_owned(),
            old_ts,
            orphan_sub_src,
        ),
    ] {
        state
            .execute(
                "INSERT INTO threads VALUES (?1, ?2, ?3, ?4, 'preview', 'hello')",
                rusqlite::params![id, rp, ts, src],
            )
            .unwrap();
        state
            .execute(
                "INSERT INTO thread_dynamic_tools VALUES (?1, 0, 'tool')",
                [id],
            )
            .unwrap();
        state
            .execute("INSERT INTO thread_read_receipts VALUES (?1, 'r1')", [id])
            .unwrap();
    }
    state
        .execute(
            "INSERT INTO thread_spawn_edges VALUES (?1, ?2, 'completed')",
            [live_rollout_id, live_subagent_id],
        )
        .unwrap();
    state
        .execute(
            "INSERT INTO thread_spawn_edges VALUES (?1, ?2, 'completed')",
            [zombie_parent_id, zombie_child_id],
        )
        .unwrap();
    state
        .execute(
            "INSERT INTO thread_spawn_edges VALUES (?1, ?2, 'completed')",
            [vanished_parent_id, orphan_subagent_id],
        )
        .unwrap();
    state
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(state);

    // 废弃的 sqlite/state_5.sqlite
    let legacy_state_db = codex.join("sqlite/state_5.sqlite");
    fs::create_dir_all(legacy_state_db.parent().unwrap()).unwrap();
    let legacy_state = rusqlite::Connection::open(&legacy_state_db).unwrap();
    legacy_state
        .execute_batch(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, updated_at INTEGER NOT NULL);",
        )
        .unwrap();
    legacy_state
        .execute(
            "INSERT INTO threads VALUES (?1, ?2, ?3)",
            rusqlite::params![
                legacy_db_zombie_id,
                missing_path.to_string_lossy().into_owned(),
                old_ts
            ],
        )
        .unwrap();
    drop(legacy_state);

    // thread_history_1.sqlite 含存活 + 僵尸会话历史
    let history_db = codex.join("thread_history_1.sqlite");
    let history = rusqlite::Connection::open(&history_db).unwrap();
    history
        .execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL;\
             CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, item_json TEXT);",
        )
        .unwrap();
    let payload = "y".repeat(2048);
    for id in [
        live_rollout_id,
        live_subagent_id,
        indexed_only_id,
        fresh_id,
        zombie_parent_id,
        zombie_child_id,
        orphan_subagent_id,
        legacy_db_zombie_id,
    ] {
        for idx in 0..40 {
            history
                .execute(
                    "INSERT INTO thread_items VALUES (?1, 't1', ?2, ?3)",
                    rusqlite::params![id, idx.to_string(), payload],
                )
                .unwrap();
        }
    }
    history
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    drop(history);

    // auto_vacuum=0 的 .codex-global-state.sqlite 制造 > 2 MiB 空闲页
    let global_db = codex.join(".codex-global-state.sqlite");
    let global = rusqlite::Connection::open(&global_db).unwrap();
    global
        .execute_batch(
            "PRAGMA auto_vacuum = NONE;\
             CREATE TABLE settings (k TEXT PRIMARY KEY, v TEXT);",
        )
        .unwrap();
    let big_val = "z".repeat(4096);
    for i in 0..700 {
        global
            .execute(
                "INSERT INTO settings VALUES (?1, ?2)",
                rusqlite::params![format!("k{i}"), big_val],
            )
            .unwrap();
    }
    global
        .execute("DELETE FROM settings WHERE k != 'k0'", [])
        .unwrap();
    drop(global);
    let global_before = fs::metadata(&global_db).unwrap().len();

    // 孤立附件、空附件目录、被粘贴索引引用的附件目录，以及空/非空工作树
    let att_empty_id = "01b00000-0000-7000-8000-0000000000a1";
    let att_orphan_id = "01b00000-0000-7000-8000-0000000000a2";
    let att_kept_id = "01b00000-0000-7000-8000-0000000000a3";
    let att_empty = codex.join("attachments").join(att_empty_id);
    let att_orphan = codex.join("attachments").join(att_orphan_id);
    let att_kept = codex.join("attachments").join(att_kept_id);
    fs::create_dir_all(&att_empty).unwrap();
    write_aged(
        &att_orphan.join("pasted-text.txt"),
        b"orphan attachment body",
        Duration::from_secs(3 * 86400),
    );
    write_aged(
        &att_kept.join("pasted-text.txt"),
        b"referenced attachment body",
        Duration::from_secs(3 * 86400),
    );
    // 空目录自身修改时间置为 3 天前（Unix 可直接改目录时间；在不支持 set_modified 的平台跳过该空目录断言）
    let _ = OpenOptions::new()
        .read(true)
        .open(&att_empty)
        .and_then(|f| f.set_modified(SystemTime::now() - Duration::from_secs(3 * 86400)));
    fs::write(
        codex.join("attachments/pasted-text-attachments.json"),
        serde_json::to_vec(&json!({
            "attachmentPaths": [att_kept.join("pasted-text.txt").display().to_string()],
            "pendingRemovalPaths": []
        }))
        .unwrap(),
    )
    .unwrap();

    let wt_empty = codex.join("worktrees/empty-branch");
    let wt_active = codex.join("worktrees/active-branch");
    fs::create_dir_all(&wt_empty).unwrap();
    write_aged(
        &wt_active.join("README.md"),
        b"keep worktree",
        Duration::from_secs(3 * 86400),
    );

    let (report, snapshot) = scan_storage_cleanup(
        "scan-zombies".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();

    let deleted = report
        .recommended
        .iter()
        .find(|item| item.id == "deleted-sessions")
        .expect("deleted-sessions recommended");
    let history_child = deleted
        .children
        .iter()
        .find(|c| c.id == "deleted-sessions:history:thread_history_1.sqlite")
        .expect("orphan history detected");
    assert_eq!(history_child.count, 4);
    assert!(
        deleted
            .children
            .iter()
            .any(|c| c.id == "deleted-sessions:state:state_5.sqlite" && c.count >= 3)
    );
    assert!(
        deleted
            .children
            .iter()
            .any(|c| c.id.starts_with("deleted-sessions:state:")
                && c.path.ends_with("state_5.sqlite"))
    );
    assert!(
        deleted
            .children
            .iter()
            .any(|c| c.id == "deleted-sessions:attachments")
    );

    let db_space = report
        .recommended
        .iter()
        .find(|item| item.id == "database-space")
        .expect("database-space recommended");
    assert!(
        db_space
            .children
            .iter()
            .any(|c| c.id == "database-space:.codex-global-state.sqlite")
    );

    let exec = execute_storage_cleanup(
        snapshot,
        &["deleted-sessions".to_string(), "database-space".to_string()],
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
    );
    assert!(exec.failed.is_empty());

    // 存活与近期会话全部完好，僵尸会话与孤立子代理在 history 和 state 库中全部清除
    for live in [live_rollout_id, live_subagent_id, indexed_only_id, fresh_id] {
        assert_eq!(
            history_rows(&history_db, live),
            40,
            "现存会话 {live} 历史必须保留"
        );
    }
    for dead in [
        zombie_parent_id,
        zombie_child_id,
        orphan_subagent_id,
        legacy_db_zombie_id,
    ] {
        assert_eq!(
            history_rows(&history_db, dead),
            0,
            "僵尸会话 {dead} 历史应已删除"
        );
    }
    let state_after = rusqlite::Connection::open(&state_db).unwrap();
    let remaining_threads: i64 = state_after
        .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_threads, 4);
    let remaining_edges: i64 = state_after
        .query_row("SELECT COUNT(*) FROM thread_spawn_edges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_edges, 1);

    let legacy_after = rusqlite::Connection::open(&legacy_state_db).unwrap();
    let legacy_count: i64 = legacy_after
        .query_row("SELECT COUNT(*) FROM threads", [], |r| r.get(0))
        .unwrap();
    assert_eq!(legacy_count, 0);

    // auto_vacuum=0 数据库经过 VACUUM 显著缩小且数据完整
    assert!(fs::metadata(&global_db).unwrap().len() < global_before / 2);
    let global_after = rusqlite::Connection::open(&global_db).unwrap();
    let check: String = global_after
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(check, "ok");
    let kept_setting: i64 = global_after
        .query_row("SELECT COUNT(*) FROM settings WHERE k = 'k0'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(kept_setting, 1);

    // 孤立附件已删除，粘贴索引引用中的附件与非空工作树保留
    assert!(!att_orphan.exists());
    assert!(att_kept.join("pasted-text.txt").exists());
    assert!(wt_active.join("README.md").exists());
}

// 扩展受管目录、打开位置登记、应用缓存、活跃日志安全截断、新增旧版遗留路径与未卸载插件残留
#[test]
fn app_caches_revealable_paths_active_logs_and_extended_legacy_scopes() {
    let mut sb = TestSandbox::new("0.5.0");
    let app_data = sb._temp.path().join("codex-app-data");
    let app_cache = sb._temp.path().join("codex-app-cache");
    let bundle_cache = sb._temp.path().join("codex-bundle-cache");
    let app_logs = sb._temp.path().join("codex-app-logs");
    let legacy_codey = sb._temp.path().join("legacy-codey");
    let external = sb._temp.path().join("external-tools");

    fs::create_dir_all(&app_data).unwrap();
    fs::write(app_data.join("Local State"), b"{}").unwrap();
    let app_cache_file = app_data.join("Default/Cache/entry.bin");
    write_aged(
        &app_cache_file,
        b"app-render-cache",
        Duration::from_secs(60),
    );
    let artifact_file = app_data.join("artifact-sessions/runtime-generations/gen-1/bundle.js");
    write_aged(
        &artifact_file,
        b"artifact-runtime-bytes",
        Duration::from_secs(60),
    );
    let pending_crash = app_data.join("Crashpad/pending/crash.dmp");
    write_aged(&pending_crash, b"crash-dump", Duration::from_secs(60));
    let metrics_file = app_data.join("BrowserMetrics-spare.pma");
    write_aged(&metrics_file, b"metrics-bytes", Duration::from_secs(60));

    let sys_code_cache = app_cache.join("Default/Code Cache/js/chunk.bin");
    write_aged(
        &sys_code_cache,
        b"macos-code-cache-payload",
        Duration::from_secs(60),
    );

    let bundle_cached = bundle_cache.join("fsCachedData/cached-resp");
    write_aged(&bundle_cached, b"nsurlcache-bytes", Duration::from_secs(60));

    let old_app_log = app_logs.join("2026/01/01/app.log");
    write_aged(
        &old_app_log,
        b"old-app-log",
        Duration::from_secs(10 * 86400),
    );

    let legacy_desktop_db = legacy_codey.join("desktop.sqlite");
    write_aged(&legacy_desktop_db, b"ancient-desktop-db", LEGACY_AGE);
    let legacy_state_dmg = sb
        .roots
        .codey_state_dir
        .join("updates/CodexPlusPlus-1.0.dmg");
    write_aged(&legacy_state_dmg, b"old-dmg-bytes", LEGACY_AGE);
    let legacy_workflow = sb.roots.codey_config_dir.join("workflow.sqlite");
    write_aged(&legacy_workflow, b"old-workflow-db", LEGACY_AGE);
    let recent_msg_bak = sb
        .roots
        .codey_config_dir
        .join("message-delete-backups/recent.json");
    write_aged(&recent_msg_bak, b"recent-backup", Duration::from_secs(60));

    let external_job = external.join("jobs/job-1.log");
    write_aged(
        &external_job,
        b"finished-job-output",
        Duration::from_secs(3 * 86400),
    );

    let plugin_sync_file = sb.roots.codex_home.join(".tmp/plugins-remote/index.json");
    write_aged(
        &plugin_sync_file,
        b"remote-plugins",
        Duration::from_secs(60),
    );
    let codex_bak = sb.roots.codex_home.join(".codex-global-state.json.bak");
    write_aged(&codex_bak, b"old-state-bak", Duration::from_secs(60));

    let gate_dir = sb
        .roots
        .codex_home
        .join(crate::subagent_gate::STATE_DIRECTORY);
    let stale_gate_session = gate_dir.join("a".repeat(64));
    write_aged(
        &stale_gate_session.join("hook-state.lock"),
        b"",
        Duration::from_secs(3 * 86400),
    );
    let plugin_trash = sb
        .roots
        .codey_state_dir
        .join("codey-plugins/.trash-abc/old.bin");
    write_aged(
        &plugin_trash,
        b"trash-bytes",
        Duration::from_secs(3 * 86400),
    );

    // 已卸载插件保留数据（有 state.json 登记 kept，未登记 removed）
    let plugins_root = sb.roots.codey_state_dir.join("codey-plugins");
    fs::write(
        plugins_root.join("state.json"),
        serde_json::to_vec(&json!({ "plugins": { "kept": {} } })).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(plugins_root.join("installed/kept/data")).unwrap();
    let uninstalled_data = plugins_root.join("installed/removed/data/cache.db");
    write_aged(
        &uninstalled_data,
        b"uninstalled-plugin-data",
        Duration::from_secs(60),
    );

    // 超过 64 KiB 的当前活跃诊断日志、错误日志与子代理追踪日志
    let big_log = vec![b'a'; 70 * 1024];
    let diag_log = sb.roots.codey_state_dir.join("codey.log");
    let err_log = sb.roots.codey_state_dir.join("codey-errors.log");
    let trace_log = gate_dir.join("subagent-traces-v1.jsonl");
    fs::write(&diag_log, &big_log).unwrap();
    fs::write(&err_log, &big_log).unwrap();
    fs::write(&trace_log, &big_log).unwrap();

    sb.roots.codex_app_data_dir = Some(app_data.clone());
    sb.roots.codex_app_cache_dir = Some(app_cache.clone());
    sb.roots.codex_bundle_cache_dir = Some(bundle_cache.clone());
    sb.roots.codex_app_logs_dir = Some(app_logs.clone());
    sb.roots.legacy_codey_dir = Some(legacy_codey.clone());

    let (report, snapshot) = scan_storage_cleanup(
        "scan-extended".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();

    // 所有新增受管根目录与其中条目均已登记为可打开位置
    for expected_root in [
        &app_data,
        &app_cache,
        &bundle_cache,
        &app_logs,
        &legacy_codey,
    ] {
        assert!(
            snapshot.revealable_paths.contains_key(expected_root),
            "根目录 {} 应可打开位置",
            expected_root.display()
        );
    }
    assert!(
        snapshot
            .revealable_paths
            .contains_key(&app_cache.join("Default"))
    );
    assert!(report.overview.iter().any(|r| r.id == "codex-app-cache"));
    assert!(report.overview.iter().any(|r| r.id == "codex-bundle-cache"));
    assert!(report.overview.iter().any(|r| r.id == "codey-legacy"));
    assert!(!snapshot.revealable_paths.contains_key(&external));

    // 推荐与手动条目均准确扫描
    let legacy = report
        .recommended
        .iter()
        .find(|i| i.id == "legacy-residues")
        .unwrap();
    assert!(
        legacy
            .children
            .iter()
            .any(|c| c.id == "legacy-residues:legacy-codey-home")
    );
    assert!(
        legacy
            .children
            .iter()
            .any(|c| c.id == "legacy-residues:state-legacy-updates")
    );
    assert!(
        legacy
            .children
            .iter()
            .any(|c| c.id == "legacy-residues:config-legacy-workflow")
    );

    let protected_legacy = report
        .protected
        .iter()
        .find(|i| i.id == "protected:legacy-residues")
        .unwrap();
    assert!(protected_legacy.overridable);

    let app_cache_item = report
        .manual
        .iter()
        .find(|i| i.id == "codex-app-cache")
        .unwrap();
    assert!(
        app_cache_item
            .children
            .iter()
            .any(|c| c.id == "codex-app-cache:artifact-runtime")
    );
    assert!(
        app_cache_item
            .children
            .iter()
            .any(|c| c.id == "codex-app-cache:system-render-cache")
    );
    assert!(
        app_cache_item
            .children
            .iter()
            .any(|c| c.id == "codex-app-cache:bundle-network-cache")
    );
    assert!(
        app_cache_item
            .children
            .iter()
            .any(|c| c.id == "codex-app-cache:crash-reports")
    );

    assert!(report.manual.iter().any(|i| i.id == "active-logs"));
    assert!(report.manual.iter().any(|i| i.id == "codex-config-backups"));
    assert!(
        report
            .manual
            .iter()
            .any(|i| i.id == "uninstalled-plugin-data")
    );

    // Codey 依赖运行中的 Codex 展示，任何清理提示均不得要求先退出 Codex
    for item in report
        .recommended
        .iter()
        .chain(report.manual.iter())
        .chain(report.protected.iter())
    {
        assert!(
            !item.basis.contains("退出 Codex") && !item.impact.contains("退出 Codex"),
            "条目 {} 不应提示先退出 Codex",
            item.id
        );
    }

    let exec = execute_storage_cleanup_with_options(
        snapshot,
        &[
            "legacy-residues".to_string(),
            "codex-temp".to_string(),
            "codex-app-cache".to_string(),
            "codex-caches".to_string(),
            "active-logs".to_string(),
            "codex-config-backups".to_string(),
            "uninstalled-plugin-data".to_string(),
            "protected:legacy-residues".to_string(),
        ],
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
        true,
    );
    assert!(exec.failed.is_empty(), "failed: {:?}", exec.failed);

    assert!(!legacy_desktop_db.exists());
    assert!(!legacy_state_dmg.exists());
    assert!(!legacy_workflow.exists());
    assert!(!recent_msg_bak.exists());
    assert!(!artifact_file.exists());
    assert!(!sys_code_cache.exists());
    assert!(!bundle_cached.exists());
    assert!(!pending_crash.exists());
    assert!(!metrics_file.exists());
    assert!(!old_app_log.exists());
    assert!(!plugin_sync_file.exists());
    assert!(!codex_bak.exists());
    assert!(!stale_gate_session.exists());
    assert!(!plugin_trash.exists());
    assert!(external_job.exists());
    assert!(!uninstalled_data.exists());
    assert!(plugins_root.join("installed/kept/data").exists());

    // 活跃日志已安全截断为 0 字节且文件保留，再次扫描不再提示
    for log_path in [&diag_log, &err_log, &trace_log] {
        assert_eq!(fs::metadata(log_path).unwrap().len(), 0);
    }
    let (rescan, _) = scan_storage_cleanup(
        "scan-extended-after".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    assert!(!rescan.manual.iter().any(|i| i.id == "active-logs"));

    // 嵌套日志目录（Windows/Linux 下 logs 在 app_data 内）不在 overview 中重复累计
    let nested_logs = app_data.join("logs");
    fs::create_dir_all(&nested_logs).unwrap();
    fs::write(nested_logs.join("run.log"), b"nested").unwrap();
    sb.roots.codex_app_logs_dir = Some(nested_logs);
    let (nested_report, _) = scan_storage_cleanup(
        "scan-nested".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    assert!(
        !nested_report
            .overview
            .iter()
            .any(|root| root.id == "codex-app-logs"),
        "嵌套在 codex-app 内部的日志目录不得在空间概览中重复计算"
    );
}

#[cfg(any(unix, windows))]
fn create_test_dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .status()
            .expect("spawn mklink /J");
        assert!(status.success(), "mklink /J failed: {status}");
    }
}

#[cfg(any(unix, windows))]
fn remove_test_dir_link(link: &Path) {
    #[cfg(unix)]
    {
        fs::remove_file(link).unwrap();
    }
    #[cfg(windows)]
    {
        fs::remove_dir(link).unwrap();
    }
}

// 受管根目录本身是符号链接或 Windows Junction 时可正常扫描、查看核验与清理；
// 目录内部链接仍拒绝跟随，且扫描后根目录链接被改向时阻止查看与删除。
#[cfg(any(unix, windows))]
#[test]
fn linked_managed_roots_scan_reveal_clean_and_block_retarget_or_inner_links() {
    let mut sb = TestSandbox::new("0.5.0");
    let real_codex = sb._temp.path().join("drive-d-codex");
    let real_state = sb._temp.path().join("drive-d-state");
    fs::create_dir_all(&real_codex).unwrap();
    fs::create_dir_all(&real_state).unwrap();

    // 将 codex_home 与 codey_state_dir 替换为指向真实目录的符号链接 / Windows 目录 Junction
    fs::remove_dir_all(&sb.roots.codex_home).unwrap();
    fs::remove_dir_all(&sb.roots.codey_state_dir).unwrap();
    create_test_dir_link(&real_codex, &sb.roots.codex_home);
    create_test_dir_link(&real_state, &sb.roots.codey_state_dir);

    // 指向 codey_state_dir 的 legacy_codey 链接应被识别为重合目录
    let legacy_alias = sb._temp.path().join("legacy-codey-alias");
    create_test_dir_link(&real_state, &legacy_alias);
    assert!(crate::fs_util::managed_paths_overlap(
        &legacy_alias,
        &sb.roots.codey_state_dir
    ));

    // 在 linked codex_home 内准备：会话表 + 线程历史残留、旧版遗留目录、模型缓存、超 64 KiB 追踪日志，
    // 以及一个试图逃逸到 user_project_dir 的目录内链接。
    let codex = &sb.roots.codex_home;
    let state_db = rusqlite::Connection::open(codex.join("state_5.sqlite")).unwrap();
    state_db
        .execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT);")
        .unwrap();
    state_db
        .execute("INSERT INTO threads VALUES (?1, '')", [LIVE_ID])
        .unwrap();
    drop(state_db);

    let history_db = codex.join("thread_history_1.sqlite");
    let history = rusqlite::Connection::open(&history_db).unwrap();
    history
        .execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL;\
             CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, item_json TEXT);\
             CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT);",
        )
        .unwrap();
    let payload = "x".repeat(4096);
    for idx in 0..8 {
        history
            .execute(
                "INSERT INTO thread_items VALUES (?1, 't1', ?2, ?3)",
                rusqlite::params![DELETED_ID, format!("del-{idx}"), payload],
            )
            .unwrap();
    }
    history
        .execute(
            "INSERT INTO thread_items VALUES (?1, 't1', 'live-1', 'keep')",
            [LIVE_ID],
        )
        .unwrap();
    drop(history);

    let legacy_file = codex.join("codey-main/old-inject.js");
    write_aged(&legacy_file, b"legacy-inject", LEGACY_AGE);
    let models_cache = codex.join("models_cache.json");
    write_aged(&models_cache, b"{\"models\":[]}", Duration::from_secs(60));
    let gate_dir = codex.join(crate::subagent_gate::STATE_DIRECTORY);
    let trace_log = gate_dir.join("subagent-traces-v1.jsonl");
    fs::create_dir_all(&gate_dir).unwrap();
    fs::write(&trace_log, vec![b't'; 70 * 1024]).unwrap();

    // 目录内链接必须继续受保护且绝不跟随删除外部文件
    let outside_secret = sb.user_project_dir.join("must-keep.txt");
    fs::write(&outside_secret, b"KEEP_ME").unwrap();
    let legacy_with_link = codex.join("codey-conversation-git-v2");
    fs::create_dir_all(&legacy_with_link).unwrap();
    create_test_dir_link(&sb.user_project_dir, &legacy_with_link.join("escape"));

    // 在 linked codey_state_dir 内准备补丁缓存与请求日志
    let patch_file = sb
        .roots
        .codey_state_dir
        .join("renderer-patch-cache/abcdef0123456789-100.11111111.js");
    write_aged(&patch_file, b"cached-patch", Duration::from_secs(60));
    let request_log = sb.roots.codey_state_dir.join("route-requests.ndjson");
    fs::write(&request_log, b"{\"id\":\"req-1\"}\n").unwrap();

    // 传入重合的 legacy_alias 验证概览去重
    sb.roots.legacy_codey_dir = Some(legacy_alias);

    let (report, snapshot) = scan_storage_cleanup(
        "scan-linked-roots".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();

    // 概览中重合的 legacy_alias 不得重复统计
    assert!(
        !report.overview.iter().any(|root| root.id == "codey-legacy"),
        "指向同一真实目录的 legacy 别名不得在概览重复统计"
    );
    assert!(report.overview.iter().any(|root| root.id == "codex-home"));

    // 各受管范围均正常进入可清理列表，而非因“受管理根目录不能是链接”落入受保护
    assert!(
        report
            .recommended
            .iter()
            .any(|i| i.id == "deleted-sessions")
    );
    assert!(report.recommended.iter().any(|i| i.id == "legacy-residues"));
    assert!(report.recommended.iter().any(|i| i.id == "patch-cache"));
    assert!(report.manual.iter().any(|i| i.id == "codex-caches"));
    assert!(report.manual.iter().any(|i| i.id == "active-logs"));
    assert!(report.manual.iter().any(|i| i.id == "request-logs"));
    for item in &report.protected {
        for detail in &item.paths {
            assert!(
                !detail
                    .note
                    .as_deref()
                    .unwrap_or("")
                    .contains("受管理根目录不能是链接"),
                "不应再将合法链接根目录下的条目误报为根目录链接错误：{:?}",
                detail
            );
        }
    }

    // 查看位置前置安全核验：根目录本身与线程历史库均应通过
    assert!(snapshot.verify_root(codex).is_ok());
    assert!(
        crate::fs_util::ensure_managed_non_symlink_path(codex, codex)
            .unwrap()
            .is_dir()
    );
    assert!(
        crate::fs_util::ensure_managed_non_symlink_path(codex, &history_db)
            .unwrap()
            .is_file()
    );

    let exec = execute_storage_cleanup_with_options(
        snapshot,
        &[
            "deleted-sessions".to_string(),
            "legacy-residues".to_string(),
            "patch-cache".to_string(),
            "codex-caches".to_string(),
            "active-logs".to_string(),
            "request-logs".to_string(),
        ],
        &DirectRequestLogBackend {
            recording_enabled: false,
        },
        false,
    );
    assert!(exec.failed.is_empty(), "failed: {:?}", exec.failed);
    assert!(exec.skipped.is_empty(), "skipped: {:?}", exec.skipped);
    assert_eq!(history_rows(&history_db, DELETED_ID), 0);
    assert_eq!(history_rows(&history_db, LIVE_ID), 1);
    assert!(!legacy_file.exists());
    assert!(!models_cache.exists());
    assert_eq!(fs::metadata(&trace_log).unwrap().len(), 0);
    assert!(!patch_file.exists());
    assert!(!request_log.exists());
    assert_eq!(fs::read(&outside_secret).unwrap(), b"KEEP_ME");

    // TOCTOU 根目录改向测试：扫描后将 codex_home 改向到其他目录，查看位置与执行清理都必须拒绝/跳过
    write_aged(
        &models_cache,
        b"{\"models\":[\"v2\"]}",
        Duration::from_secs(60),
    );
    let (_rescan, retarget_snapshot) = scan_storage_cleanup(
        "scan-before-retarget".to_string(),
        sb.roots.clone(),
        &CancelFlag::new(),
    )
    .unwrap();
    let retargeted_dir = sb._temp.path().join("retargeted-codex");
    fs::create_dir_all(&retargeted_dir).unwrap();
    let retargeted_cache = retargeted_dir.join("models_cache.json");
    fs::write(&retargeted_cache, b"DO_NOT_DELETE_RETARGETED").unwrap();

    remove_test_dir_link(&sb.roots.codex_home);
    create_test_dir_link(&retargeted_dir, &sb.roots.codex_home);

    let reveal_err =
        reveal_verified_storage_path(&retarget_snapshot, &models_cache.display().to_string())
            .unwrap_err();
    assert!(
        reveal_err.contains("指向已变化"),
        "expected retarget error, got: {reveal_err}"
    );

    let retarget_exec = execute_storage_cleanup(
        retarget_snapshot,
        &["codex-caches".to_string()],
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
    );
    assert!(retarget_exec.cleaned.is_empty());
    assert!(!retarget_exec.skipped.is_empty());
    assert_eq!(
        fs::read(&retargeted_cache).unwrap(),
        b"DO_NOT_DELETE_RETARGETED"
    );
}

#[test]
fn normalize_windows_explorer_path_strips_extended_prefix_and_normalizes_slashes() {
    assert_eq!(
        executor::normalize_windows_explorer_path(Path::new(
            r"\\?\C:\Users\15747\.codex\tmp/arg0/file"
        )),
        PathBuf::from(r"C:\Users\15747\.codex\tmp\arg0\file")
    );
    assert_eq!(
        executor::normalize_windows_explorer_path(Path::new(r"\\?\UNC\srv\share\dir/file")),
        PathBuf::from(r"\\srv\share\dir\file")
    );
    assert_eq!(
        executor::normalize_windows_explorer_path(Path::new(
            r"C:\Users\John Doe\.codex\Default/Code Cache/entry.bin"
        )),
        PathBuf::from(r"C:\Users\John Doe\.codex\Default\Code Cache\entry.bin")
    );
}

#[test]
#[ignore = "仅在临时 SQLite 数据库上测量无索引历史表"]
fn orphan_history_latency() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("thread_history_1.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE thread_items(thread_id TEXT, item_json TEXT);
         WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4000)
         INSERT INTO thread_items SELECT printf('019ff8aa-0b6e-7a01-a605-%012x', i), 'hello' FROM n;"
    ).unwrap();
    let known = codex_threads::KnownThreads::load(dir.path()).unwrap();
    let mut samples = Vec::new();
    for _ in 0..6 {
        let start = std::time::Instant::now();
        let history = codex_threads::inspect_orphan_history(&path, &known).unwrap();
        samples.push(start.elapsed());
        assert_eq!(history.thread_ids.len(), 4000);
        assert_eq!(history.estimated_bytes, 4000 * (96 + 5));
    }
    samples[1..].sort();
    println!("orphan_history rows=4000 median={:?}", samples[3]);
}

#[test]
fn registered_parent_after_preview_protects_the_entire_segment() {
    let sb = TestSandbox::new("0.5.0");
    let home = &sb.roots.codex_home;
    let dir = home.join("sessions");
    fs::create_dir(&dir).unwrap();
    let file = dir.join(format!("rollout-{LIVE_ID}_{DELETED_ID}.jsonl"));
    fs::write(
        &file,
        json!({"type":"session_meta","payload":{"id":LIVE_ID}}).to_string(),
    )
    .unwrap();
    let (report, snapshot) =
        scan_storage_cleanup("parent".into(), sb.roots.clone(), &CancelFlag::new()).unwrap();
    let item = report
        .protected
        .iter()
        .find(|item| item.category == CleanupCategory::OrphanSessionRollout)
        .unwrap();
    assert!(item.overridable);
    fs::write(
        home.join("session_index.jsonl"),
        json!({"id":LIVE_ID.to_ascii_uppercase()}).to_string(),
    )
    .unwrap();
    let result = execute_storage_cleanup_with_options(
        snapshot,
        std::slice::from_ref(&item.id),
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
        true,
    );
    assert!(file.is_file());
    assert!(result.cleaned.is_empty());
    assert!(!result.skipped.is_empty());
}

#[test]
fn orphan_scan_checks_relative_paths_and_counts_utf8_bytes_across_tables() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    fs::write(home.join("relative.jsonl"), "data").unwrap();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT, rollout_path TEXT);")
        .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1,'relative.jsonl')",
        [LIVE_ID],
    )
    .unwrap();
    let path = home.join("thread_history_1.sqlite");
    let history = rusqlite::Connection::open(&path).unwrap();
    history
        .execute_batch(
            "CREATE TABLE thread_items(thread_id TEXT, item_json TEXT);
                           CREATE TABLE thread_turns(thread_id TEXT);",
        )
        .unwrap();
    let uppercase = DELETED_ID.to_ascii_uppercase();
    history
        .execute(
            "INSERT INTO thread_items VALUES (?1, '会话'), (?1, NULL), (?2, 'active')",
            [&uppercase, LIVE_ID],
        )
        .unwrap();
    history
        .execute("INSERT INTO thread_turns VALUES (?1)", [&uppercase])
        .unwrap();
    let known = codex_threads::KnownThreads::load(home).unwrap();
    assert!(known.contains(LIVE_ID));
    let orphans = codex_threads::inspect_orphan_history(&path, &known).unwrap();
    assert_eq!(orphans.thread_ids, std::slice::from_ref(&uppercase));
    assert_eq!(orphans.estimated_bytes, 96 * 2 + 6 + 128);
    let identity = crate::fs_util::FileFingerprint::from_metadata(&fs::metadata(&path).unwrap());
    codex_threads::delete_orphan_history(home, &path, &identity, &orphans.thread_ids).unwrap();
    assert_eq!(history_rows(&path, &uppercase), 0);
    assert_eq!(history_rows(&path, LIVE_ID), 1);
}

#[test]
fn broken_index_or_database_directory_never_confirms_orphan_status() {
    let home = tempfile::tempdir().unwrap();
    let index = home.path().join("session_index.jsonl");
    fs::write(&index, format!("{{\"id\":\"{LIVE_ID}\"}}\n{{\"id\":")).unwrap();
    let err = codex_threads::KnownThreads::load(home.path())
        .err()
        .unwrap();
    assert!(err.contains("第 2 行"));
    fs::remove_file(index).unwrap();
    fs::write(home.path().join("sqlite"), "not a directory").unwrap();
    let err = codex_threads::KnownThreads::load(home.path())
        .err()
        .unwrap();
    assert!(err.contains("sqlite"));
}

#[test]
fn restored_references_after_preview_protect_attachments_and_session_files() {
    let sb = TestSandbox::new("0.5.0");
    let home = &sb.roots.codex_home;
    let index = home.join("session_index.jsonl");
    fs::write(&index, format!("{{\"id\":\"{LIVE_ID}\"}}\n")).unwrap();
    let model = home.join(format!("codey-session-models/{DELETED_ID}.json"));
    let restored_id = Uuid::new_v4().to_string();
    let restored_model = home.join(format!("codey-session-models/{restored_id}.json"));
    let file = home.join(format!("attachments/{INDEXED_ID}/pasted-text.txt"));
    let db_file = home.join(format!("attachments/{ROLLOUT_ONLY_ID}/file.txt"));
    let orphan = home.join(format!("attachments/{DELETED_ID}/orphan.txt"));
    let unused = home.join(format!("attachments/{}/unused.txt", Uuid::new_v4()));
    for path in [&model, &restored_model, &file, &db_file, &orphan, &unused] {
        write_aged(path, b"keep until checked", Duration::from_secs(3 * 86400));
    }
    let (_, snapshot) =
        scan_storage_cleanup("new-refs".to_string(), sb.roots.clone(), &CancelFlag::new()).unwrap();
    assert!(
        snapshot
            .actions
            .contains_key("deleted-sessions:attachments")
    );
    assert!(
        snapshot
            .actions
            .contains_key("deleted-sessions:session-models")
    );
    fs::write(
        &index,
        format!("{{\"id\":\"{LIVE_ID}\"}}\n{{\"id\":\"{DELETED_ID}\"}}\n"),
    )
    .unwrap();
    fs::write(
        home.join("attachments/pasted-text-attachments.json"),
        json!({"attachmentPaths":[file]}).to_string(),
    )
    .unwrap();
    fs::create_dir_all(home.join("sessions")).unwrap();
    fs::write(
        home.join(format!("sessions/rollout-{}_backup.jsonl", Uuid::new_v4())),
        json!({"type":"session_meta","payload":{"id":restored_id}}).to_string(),
    )
    .unwrap();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute("CREATE TABLE thread_attachments(payload TEXT)", [])
        .unwrap();
    db.execute(
        "INSERT INTO thread_attachments VALUES (?1)",
        [format!("附件--{ROLLOUT_ONLY_ID}")],
    )
    .unwrap();
    drop(db);
    let results = execute_storage_cleanup(
        snapshot,
        &["deleted-sessions".into()],
        &PrecomputedBackend(RouteRequestLogClearResult::failed(false, "unused")),
    );
    assert!(results.failed.is_empty());
    assert!(!unused.exists(), "其他无引用的附件仍可清理");
    for path in [&model, &restored_model, &file, &db_file, &orphan] {
        assert!(path.exists(), "已恢复的引用不应被清理 {}", path.display());
    }
    assert!(
        results
            .skipped
            .iter()
            .any(|entry| entry.reason.as_deref().is_some_and(|s| s.contains("引用")))
    );
}

#[test]
fn malformed_pasted_attachment_index_cannot_authorize_deletion() {
    let sb = TestSandbox::new("0.5.0");
    let home = &sb.roots.codex_home;
    fs::write(
        home.join("session_index.jsonl"),
        format!("{{\"id\":\"{LIVE_ID}\"}}\n"),
    )
    .unwrap();
    let file = home.join(format!("attachments/{DELETED_ID}/pasted-text.txt"));
    write_aged(&file, b"important", Duration::from_secs(3 * 86400));
    for malformed in [
        json!({"unknown":[]}),
        json!({"attachmentPaths":"wrong"}),
        json!({"attachmentPaths":[null]}),
    ] {
        fs::write(
            home.join("attachments/pasted-text-attachments.json"),
            malformed.to_string(),
        )
        .unwrap();
        let (report, snapshot) =
            scan_storage_cleanup("invalid-index".into(), sb.roots.clone(), &CancelFlag::new())
                .unwrap();
        assert!(
            !snapshot
                .actions
                .contains_key("deleted-sessions:attachments"),
            "{malformed}"
        );
        assert!(
            report
                .unscanned_scopes
                .iter()
                .any(|scope| scope.reason.contains("attachmentPaths"))
        );
    }
}

#[test]
fn overview_counts_overlapping_members_once_per_row_and_roots_independently() {
    let sb = TestSandbox::new("1.0");
    let home = &sb.roots.codex_home;
    let cache = home.join("cache");
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join("file"), [0; 32]).unwrap();
    fs::write(home.join("state.db"), [0; 32]).unwrap();
    fs::write(home.join("state.db-wal"), [0; 32]).unwrap();
    let (mut roots, errors) = overview::scan_storage_overview(&sb.roots, &CancelFlag::new());
    assert!(errors.is_empty());
    roots.retain(|root| root.id == "codex-home");
    let mut nested = roots[0].clone();
    nested.path = cache.display().to_string();
    nested.entries.clear();
    nested.total_bytes = 9;
    roots.push(nested);
    let entries = &mut roots[0].entries;
    assert_eq!(entries[0].name, "state.db");
    assert_eq!(entries[1].name, "cache");
    entries[1]
        .members
        .extend([cache.join("file"), cache.clone()]);
    let paths = [
        (home.clone(), 2),
        (home.join("cache//./file"), 5),
        (home.join("cache//./file"), 5),
        (home.join("cache-more"), 3),
        (home.join("state.db"), 7),
        (home.join("state.db-wal"), 11),
        (home.with_file_name("codex-home-other").join("cache"), 13),
    ];
    overview::attribute_cleanable_bytes(&mut roots, &paths);
    assert_eq!(roots[0].cleanable_bytes, 33);
    assert_eq!(roots[0].entries[0].cleanable_bytes, 18);
    assert_eq!(roots[0].entries[1].cleanable_bytes, 10);
    assert_eq!(roots[1].cleanable_bytes, 9);
    let overflow = [(cache.clone(), 1), (cache, u64::MAX), (home.clone(), 0)];
    for rows in [&overflow[..2], &overflow[..]] {
        overview::attribute_cleanable_bytes(&mut roots, rows);
        assert_eq!(roots[0].cleanable_bytes, 96);
        assert_eq!(roots[0].entries[0].cleanable_bytes, 0);
        assert_eq!(roots[0].entries[1].cleanable_bytes, 32);
    }
}

#[test]
fn history_delete_respects_restored_sessions_and_rolls_back_a_partial_batch_on_trigger() {
    let sb = TestSandbox::new("1.0");
    let home = &sb.roots.codex_home;
    let path = home.join("thread_history_1.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(&format!(
        "CREATE TABLE thread_items(thread_id TEXT);
         CREATE TABLE thread_turns(thread_id TEXT);
         CREATE TRIGGER protect_turn BEFORE DELETE ON thread_turns
         WHEN OLD.thread_id = '{DELETED_ID}' BEGIN SELECT RAISE(ABORT, 'protected'); END;"
    ))
    .unwrap();
    let mut ids = vec![LIVE_ID.to_owned()];
    ids.extend((0..16).map(|_| Uuid::new_v4().to_string()));
    ids.push(DELETED_ID.to_owned());
    for id in &ids {
        db.execute("INSERT INTO thread_items VALUES (?1)", [id])
            .unwrap();
    }
    db.execute_batch("INSERT INTO thread_turns SELECT * FROM thread_items")
        .unwrap();
    let identity = crate::fs_util::FileFingerprint::from_metadata(&fs::metadata(&path).unwrap());
    fs::write(
        home.join("session_index.jsonl"),
        json!({"id": LIVE_ID}).to_string(),
    )
    .unwrap();
    let err = codex_threads::delete_orphan_history(home, &path, &identity, &ids)
        .err()
        .unwrap();
    assert!(err.contains("protected"), "{err}");
    for table in ["thread_items", "thread_turns"] {
        let rows: Vec<String> = db
            .prepare(&format!("SELECT thread_id FROM {table} ORDER BY rowid"))
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(rows, [LIVE_ID, DELETED_ID]);
    }
}

#[test]
fn state_delete_preserves_live_relations_and_rolls_back_only_the_failed_batch() {
    let sb = TestSandbox::new("1.0");
    let home = &sb.roots.codex_home;
    fs::write(
        home.join("session_index.jsonl"),
        json!({"id": LIVE_ID}).to_string(),
    )
    .unwrap();
    let path = home.join("state_5.sqlite");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT);
         CREATE TABLE thread_spawn_edges(parent_thread_id TEXT REFERENCES threads(id),
                                         child_thread_id TEXT REFERENCES threads(id));
         CREATE TABLE queued_items(thread_id TEXT REFERENCES threads(id));
         CREATE TABLE future_table(thread_id TEXT REFERENCES threads(id));",
    )
    .unwrap();
    let mut ids: Vec<_> = (0..34).map(|_| Uuid::new_v4().to_string()).collect();
    ids.extend([LIVE_ID.to_string(), INDEXED_ID.to_string()]);
    for id in &ids {
        db.execute("INSERT INTO threads VALUES (?1, 'missing')", [id])
            .unwrap();
        db.execute("INSERT INTO queued_items VALUES (?1)", [id])
            .unwrap();
    }
    for (parent, child) in [(0, 32), (33, 1), (32, 33), (34, 35)] {
        db.execute(
            "INSERT INTO thread_spawn_edges VALUES (?1, ?2)",
            [&ids[parent], &ids[child]],
        )
        .unwrap();
    }
    db.execute("INSERT INTO future_table VALUES (?1)", [&ids[33]])
        .unwrap();
    let identity = crate::fs_util::FileFingerprint::from_metadata(&fs::metadata(&path).unwrap());
    let error = codex_threads::delete_orphan_state_threads(home, &path, &identity, &ids)
        .err()
        .unwrap();
    assert!(error.contains("删除 threads"), "{error}");
    assert!(!error.contains(&ids[33]));
    let counts = || {
        db.query_row(
            "SELECT (SELECT count(*) FROM threads), (SELECT count(*) FROM queued_items),
                    (SELECT count(*) FROM thread_spawn_edges)",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .unwrap()
    };
    assert_eq!(counts(), (4, 4, 2));
    db.execute("DELETE FROM future_table", []).unwrap();
    let result =
        codex_threads::delete_orphan_state_threads(home, &path, &identity, &ids[32..]).unwrap();
    assert_eq!((result.affected, result.skipped), (2, 2));
    assert_eq!(counts(), (2, 2, 1));
    let remaining: String = db
        .query_row("SELECT parent_thread_id FROM thread_spawn_edges", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(remaining, LIVE_ID);
}

#[test]
#[ignore = "测量完整清理清单归属到空间概览的耗时"]
fn storage_attribution_scale_bench() {
    let sb = TestSandbox::new("1.0");
    for root in [
        &sb.roots.codex_home,
        &sb.roots.codey_state_dir,
        &sb.roots.codey_config_dir,
    ] {
        for i in 0..16 {
            fs::write(root.join(format!("dir{i:02}")), vec![0; 8192]).unwrap();
        }
    }
    let (mut roots, errors) = overview::scan_storage_overview(&sb.roots, &CancelFlag::new());
    assert!(errors.is_empty());
    assert_eq!(roots.len(), 3);
    for n in [96, 9_600, 96_000] {
        let paths: Vec<_> = (0..n)
            .map(|i| {
                let entry = &roots[i % 3].entries[i % 16];
                (entry.members[0].join(format!("child/{i}")), 1)
            })
            .collect();
        let mut samples = vec![];
        for _ in 0..11 {
            let start = std::time::Instant::now();
            overview::attribute_cleanable_bytes(&mut roots, &paths);
            samples.push(start.elapsed());
            for root in &roots {
                assert_eq!(root.cleanable_bytes, n as u64 / 3);
                assert!(
                    root.entries
                        .iter()
                        .all(|e| e.cleanable_bytes == n as u64 / 48)
                );
            }
        }
        samples[1..].sort();
        println!(
            "attribute paths={n} first={:?} p50={:?} p95={:?}",
            samples[0], samples[5], samples[10]
        );
    }
}

#[test]
#[ignore = "在临时数据库中测量孤立会话清理，含来源核对与数据库整理"]
fn orphan_delete_scale_bench() {
    use crate::fs_util::FileFingerprint;
    let live = "01b00000-0000-7000-8000-000000000000";
    for (n, indexed) in [(32, false), (512, false), (512, true)] {
        let ids: Vec<_> = (1..=n)
            .map(|i| format!("01b00000-0000-7000-8000-{i:012}"))
            .collect();
        let mut samples = vec![];
        for _ in 0..11 {
            let sb = TestSandbox::new("1.0");
            let home = &sb.roots.codex_home;
            fs::write(
                home.join("session_index.jsonl"),
                json!({"id": live}).to_string(),
            )
            .unwrap();
            let db = home.join("state_5.sqlite");
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT);
                CREATE TABLE thread_attachments(thread_id TEXT REFERENCES threads(id));
                BEGIN;",
            )
            .unwrap();
            for id in ids.iter().map(String::as_str).chain([live]) {
                conn.execute("INSERT INTO threads VALUES (?1, 'missing')", [id])
                    .unwrap();
                conn.execute("WITH RECURSIVE seq(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM seq WHERE i < 32)
                    INSERT INTO thread_attachments SELECT ?1 FROM seq", [id]).unwrap();
            }
            conn.execute_batch("COMMIT").unwrap();
            if indexed {
                conn.execute_batch("CREATE INDEX by_thread ON thread_attachments(thread_id)")
                    .unwrap();
            }
            drop(conn);
            let identity = FileFingerprint::from_metadata(&fs::metadata(&db).unwrap());
            let start = std::time::Instant::now();
            let result =
                codex_threads::delete_orphan_state_threads(home, &db, &identity, &ids).unwrap();
            samples.push(start.elapsed());
            assert_eq!((result.affected, result.skipped), (n, 0));
            let conn = codex_threads::open_read_only(&db).unwrap();
            let remaining: (i64, i64) = conn
                .query_row(
                    "SELECT COUNT(*), SUM(thread_id = ?1) FROM thread_attachments",
                    [live],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(remaining, (32, 32));
        }
        samples[1..].sort();
        println!(
            "delete ids={n} indexed={indexed} first={:?} p50={:?} p95={:?}",
            samples[0], samples[5], samples[10]
        );
    }
}
