import assert from "node:assert/strict";
import test from "node:test";

import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";

const api = await loadTypeScriptModule(new URL("../src/api.ts", import.meta.url));
const state = await loadTypeScriptModule(
  new URL("../src/features/storage-cleanup/state.ts", import.meta.url),
);

function createSampleReport() {
  return {
    status: "ok",
    scanId: "scan-test-1",
    scannedAtMs: 1733100000000,
    codexHome: "/Users/demo/.codex",
    recommended: [
      {
        id: "updates",
        group: "recommended",
        category: "updates",
        title: "旧更新安装包和中断下载",
        sourceLabel: "Codey 更新目录",
        basis: "已完成安装的下载副本",
        impact: "保留已安装版本，再次使用该安装包需要重新下载",
        count: 2,
        countUnit: "个文件",
        sizeBytes: 30_000_000,
        showSize: true,
        selectable: true,
        defaultSelected: true,
        paths: [{ path: "/updates/v0.1.0/Codey.zip", sizeBytes: 30_000_000 }],
        pathsTruncatedCount: 0,
      },
      {
        id: "patch-cache",
        group: "recommended",
        category: "patchCache",
        title: "页面补丁缓存",
        sourceLabel: "页面补丁缓存目录",
        basis: "可重建缓存",
        impact: "下次访问时重新生成，首次加载可能稍慢",
        count: 5,
        countUnit: "个缓存文件",
        sizeBytes: 10_000_000,
        showSize: true,
        selectable: true,
        defaultSelected: true,
        paths: [],
        pathsTruncatedCount: 5,
      },
    ],
    manual: [
      {
        id: "request-logs",
        group: "manual",
        category: "requestLogs",
        title: "全部本地请求日志",
        sourceLabel: "Codey 状态目录",
        basis: "作为一个整体清理",
        impact: "请求明细及依赖它们的历史用量、速度和错误统计一并清空",
        count: 2,
        countUnit: "个日志文件",
        sizeBytes: 8_000_000,
        showSize: true,
        selectable: true,
        defaultSelected: false,
        paths: [{ path: "/state/route-requests.sqlite3", sizeBytes: 8_000_000 }],
        pathsTruncatedCount: 0,
      },
      {
        id: "startup-backups",
        group: "manual",
        category: "startupBackups",
        title: "旧启动配置备份",
        sourceLabel: "Codey 启动备份目录",
        basis: "超出保留数量且无恢复引用",
        impact: "失去从所选旧副本恢复启动配置的能力",
        count: 2,
        countUnit: "份备份",
        sizeBytes: 50_000,
        showSize: true,
        selectable: true,
        defaultSelected: false,
        paths: [],
        pathsTruncatedCount: 0,
        children: [
          {
            id: "startup-backup:1000-1",
            title: "启动配置备份 · 1000-1",
            path: "/config/codex-backups/1000-1",
            count: 2,
            countUnit: "个文件",
            sizeBytes: 30_000,
          },
          {
            id: "startup-backup:2000-1",
            title: "启动配置备份 · 2000-1",
            path: "/config/codex-backups/2000-1",
            count: 2,
            countUnit: "个文件",
            sizeBytes: 20_000,
          },
        ],
      },
    ],
    protected: [
      {
        id: "protected:orphan-session:0",
        group: "protected",
        category: "orphanSessionRollout",
        title: "待核对会话正文 · 01900000",
        sourceLabel: "Codex 普通会话目录",
        basis: "磁盘有会话正文，索引中没有条目",
        impact: "受保护不删除",
        count: 1,
        countUnit: "个会话文件",
        sizeBytes: 999_999,
        showSize: true,
        selectable: false,
        defaultSelected: false,
        paths: [{ path: "/codex/sessions/rollout.jsonl", sizeBytes: 999_999 }],
        pathsTruncatedCount: 0,
      },
    ],
    unscannedScopes: [],
    overview: [
      {
        id: "codex-home",
        label: "Codex 数据目录",
        path: "/Users/demo/.codex",
        totalBytes: 200_000_000,
        cleanableBytes: 10_000_000,
        entries: [],
        otherEntriesCount: 0,
        otherEntriesBytes: 0,
        incomplete: false,
      },
    ],
    recommendedTotalBytes: 40_000_000,
    cleanableTotalBytes: 48_050_000,
    protectedTotalBytes: 999_999,
  };
}

test("storage cleanup API commands are registered in whitelist", () => {
  for (const cmd of [
    "scan_storage_cleanup",
    "cancel_storage_cleanup_scan",
    "get_storage_cleanup_scan_progress",
    "execute_storage_cleanup",
    "reveal_storage_cleanup_path",
  ]) {
    assert.equal(api.isCodeyApiCommand(cmd), true);
    assert.equal(api.codeyApiPath(cmd), `/api/${cmd}`);
  }
});

test("default selection checks only recommended items and excludes protected bytes", () => {
  const report = createSampleReport();
  const initial = state.initialSelectedIds(report);
  assert.deepEqual([...initial].sort(), ["patch-cache", "updates"]);

  const summary = state.computeSelectionSummary(report, initial);
  assert.equal(summary.canPreview, true);
  assert.equal(summary.estimatedBytes, 40_000_000);
  assert.equal(summary.includesRequestLogs, false);
  assert.deepEqual(summary.payloadIds, ["updates", "patch-cache"]);

  // 即使外部注入受保护 ID，也不会进入待执行 payload 或计入预计释放空间
  const tampered = new Set([...initial, "protected:orphan-session:0"]);
  const tamperedSummary = state.computeSelectionSummary(report, tampered);
  assert.equal(tamperedSummary.estimatedBytes, 40_000_000);
  assert.deepEqual(tamperedSummary.payloadIds, ["updates", "patch-cache"]);
});

test("clearing all selections disables preview button", () => {
  const report = createSampleReport();
  const emptySummary = state.computeSelectionSummary(report, new Set());
  assert.equal(emptySummary.canPreview, false);
  assert.equal(emptySummary.estimatedBytes, 0);
  assert.deepEqual(emptySummary.payloadIds, []);
});

test("startup backups support tri-state parent and per-backup selection", () => {
  const report = createSampleReport();
  const backupItem = report.manual[1];
  let selected = new Set();

  assert.equal(state.getItemCheckedState(backupItem, selected), false);

  // 单独勾选第一份旧备份 -> 父项呈半选 indeterminate，预计大小仅计入所选副本
  selected = state.toggleSubItem(backupItem, "startup-backup:1000-1", selected);
  assert.equal(state.getItemCheckedState(backupItem, selected), "indeterminate");
  let summary = state.computeSelectionSummary(report, selected);
  assert.equal(summary.estimatedBytes, 30_000);
  assert.deepEqual(summary.payloadIds, ["startup-backup:1000-1"]);

  // 半选时点击父项 -> 全选所有旧备份副本
  selected = state.toggleParentItem(backupItem, selected);
  assert.equal(state.getItemCheckedState(backupItem, selected), true);
  summary = state.computeSelectionSummary(report, selected);
  assert.equal(summary.estimatedBytes, 50_000);
  assert.deepEqual(summary.payloadIds, [
    "startup-backup:1000-1",
    "startup-backup:2000-1",
  ]);

  // 全选时再次点击父项 -> 全部取消
  selected = state.toggleParentItem(backupItem, selected);
  assert.equal(state.getItemCheckedState(backupItem, selected), false);
  assert.equal(state.computeSelectionSummary(report, selected).canPreview, false);
});

test("selecting request logs enforces exact title and statistical impact flag", () => {
  const report = createSampleReport();
  const requestLogsItem = report.manual[0];
  const selected = state.toggleParentItem(requestLogsItem, new Set());
  const summary = state.computeSelectionSummary(report, selected);

  assert.equal(summary.includesRequestLogs, true);
  assert.equal(summary.selectedItems.length, 1);
  assert.equal(summary.selectedItems[0].title, "全部本地请求日志");
  assert.match(
    summary.selectedItems[0].impact,
    /历史用量、速度和错误统计一并清空/,
  );
});

test("group select-all toggles every selectable item and child in the group", () => {
  const report = createSampleReport();
  let selected = state.setGroupSelection(report.manual, new Set(), true);
  assert.equal(state.isGroupFullySelected(report.manual, selected), true);
  assert.deepEqual(
    [...selected].sort(),
    ["request-logs", "startup-backup:1000-1", "startup-backup:2000-1"],
  );
  selected = state.setGroupSelection(report.manual, selected, false);
  assert.equal(selected.size, 0);
  assert.equal(state.isGroupFullySelected(report.protected, new Set()), false);
});

test("rescan keeps user choices for surviving items and defaults new ones", () => {
  const previous = createSampleReport();
  // 用户取消了 updates，并手动勾选了一份启动备份
  const chosen = new Set(["patch-cache", "startup-backup:2000-1"]);
  const next = createSampleReport();
  next.scanId = "scan-test-2";
  next.recommended.push({
    ...next.recommended[0],
    id: "legacy-residues",
    category: "legacyResidue",
    children: [
      { id: "legacy-residues:session-backups", title: "旧版会话删除备份", path: "/config/session-backups", count: 1, countUnit: "个目录", sizeBytes: 5 },
    ],
  });
  const reconciled = state.reconcileSelection(previous, chosen, next);
  assert.deepEqual(
    [...reconciled].sort(),
    ["legacy-residues:session-backups", "patch-cache", "startup-backup:2000-1"],
  );
  assert.deepEqual(
    [...state.reconcileSelection(null, chosen, next)].sort(),
    ["legacy-residues:session-backups", "patch-cache", "updates"],
  );
});

test("storage breakdown splits total usage without double counting", () => {
  const report = createSampleReport();
  const breakdown = state.computeStorageBreakdown(report, { estimatedBytes: 40_000_000, protectedBytes: 0 });
  assert.equal(breakdown.totalBytes, 200_000_000);
  assert.equal(breakdown.selectedBytes, 40_000_000);
  assert.equal(breakdown.unselectedCleanableBytes, 8_050_000);
  assert.equal(breakdown.protectedBytes, 999_999);
  assert.equal(
    breakdown.selectedBytes + breakdown.unselectedCleanableBytes + breakdown.protectedBytes + breakdown.otherBytes,
    breakdown.totalBytes,
  );
  assert.equal(state.computeStorageBreakdown(null, { estimatedBytes: 10, protectedBytes: 0 }).totalBytes, 0);
});

test("selection summary flags Codex cache so the confirm dialog can warn", () => {
  const report = createSampleReport();
  report.manual.push({
    ...report.manual[1],
    id: "codex-caches",
    category: "codexCache",
    children: [
      { id: "codex-caches:remote-catalogs", title: "Codex 应用与插件目录缓存", path: "/codex/cache", count: 1, countUnit: "项", sizeBytes: 10 },
    ],
  });
  const summary = state.computeSelectionSummary(report, new Set(["codex-caches:remote-catalogs"]));
  assert.equal(summary.includesCodexCache, true);
  assert.deepEqual(summary.payloadIds, ["codex-caches:remote-catalogs"]);
});

test("selection summary flags Codex runtime copies as cache cleanup", () => {
  const report = createSampleReport();
  report.recommended.push({
    ...report.recommended[0],
    id: "codex-runtime",
    category: "codexRuntime",
    children: [
      { id: "codex-runtime:stale-copies", title: "历史运行副本", path: "/local/Codey/codex-runtime/old", count: 1, countUnit: "个目录", sizeBytes: 10 },
    ],
  });
  const summary = state.computeSelectionSummary(report, new Set(["codex-runtime:stale-copies"]));
  assert.equal(summary.includesCodexCache, true);
  assert.deepEqual(summary.payloadIds, ["codex-runtime:stale-copies"]);
});

test("selection summary flags database maintenance for deleted session history and free pages", () => {
  const report = createSampleReport();
  report.recommended.push(
    {
      ...report.manual[1],
      id: "deleted-sessions",
      group: "recommended",
      category: "deletedSessionData",
      defaultSelected: true,
      children: [
        { id: "deleted-sessions:history:thread_history_1.sqlite", title: "线程历史中的已删除会话", path: "/codex/thread_history_1.sqlite", count: 3, countUnit: "个会话", sizeBytes: 30 },
        { id: "deleted-sessions:session-models", title: "Codey 会话模型记录", path: "/codex/codey-session-models", count: 2, countUnit: "个文件", sizeBytes: 4 },
      ],
    },
  );
  const onlyFiles = state.computeSelectionSummary(report, new Set(["deleted-sessions:session-models"]));
  assert.equal(onlyFiles.includesDatabaseMaintenance, false);
  const withHistory = state.computeSelectionSummary(report, state.initialSelectedIds(report));
  assert.equal(withHistory.includesDatabaseMaintenance, true);
  assert.ok(withHistory.payloadIds.includes("deleted-sessions:history:thread_history_1.sqlite"));

  report.recommended[report.recommended.length - 1].children.push({
    id: "deleted-sessions:state:state_5.sqlite",
    title: "僵尸会话与孤立子代理记录（state_5.sqlite）",
    path: "/codex/state_5.sqlite",
    count: 5,
    countUnit: "个会话",
    sizeBytes: 4096,
  });
  const withState = state.computeSelectionSummary(
    report,
    new Set(["deleted-sessions:state:state_5.sqlite"]),
  );
  assert.equal(withState.includesDatabaseMaintenance, true);
});

test("overridable protected items are opt-in, counted separately and never reconciled", () => {
  const report = createSampleReport();
  const orphan = report.protected[0];
  orphan.overridable = true;
  orphan.overridableBytes = 999_999;
  assert.equal(state.initialSelectedIds(report).has(orphan.id), false);

  const selected = state.toggleParentItem(orphan, state.initialSelectedIds(report));
  assert.equal(state.getItemCheckedState(orphan, selected), true);
  const summary = state.computeSelectionSummary(report, selected);
  assert.equal(summary.includesProtected, true);
  assert.equal(summary.protectedBytes, 999_999);
  assert.equal(summary.estimatedBytes, 40_000_000 + 999_999);
  assert.ok(summary.selectedItems.some((item) => item.id === orphan.id && item.isProtected));

  const breakdown = state.computeStorageBreakdown(report, summary);
  assert.equal(breakdown.selectedBytes, 40_000_000 + 999_999);
  assert.equal(breakdown.protectedBytes, 0);

  // 重新扫描后受保护条目的勾选不沿用，必须重新手动选择
  const next = createSampleReport();
  next.protected[0].overridable = true;
  assert.equal(state.reconcileSelection(report, selected, next).has(orphan.id), false);
});
