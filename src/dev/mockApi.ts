// Development-only preview data and a mock Codey bridge API. Loaded from
// main.tsx via a dynamic import that only exists in Vite dev builds, so this
// module never ships in the production overlay.
import type { ProviderStatus, Config, ModelState, OfficialAccount, Profile, LocalOlemVersion, OlemStatus } from "../App.types";
import { pluginConfigBusinessValuesEqual, type CodeyPlugin } from "../codeyPlugins";
import { parsePluginConfigDocument } from "../pluginConfigDocument";
import { createCodexExtensionsPreview } from "./codexExtensionsMock";
import {
  AUTO_REVIEW_MODEL,
  includesModelId,
  modelIdsEqual,
  modelKey,
  uniqueModelIds,
} from "../modelIds";
import { routeModelAlias, routeProviderId } from "../modelRoutes";
import { fallbackRouteShortName, validateThirdPartyRouteShortName } from "../routeShortNames";
import { MAX_ROUTE_NAME_CHARACTERS, validateOfficialRouteSettings } from "../officialRouteSettings";
import { previewOfficialModels, previewUpstreamModels } from "./previewModels";

function eligiblePreviewOutputDurationMs(item: {
  outputTokens?: number | null;
  totalDurationMs: number;
  routerPreUpstreamMs?: number | null;
  upstreamFirstByteMs?: number | null;
}) {
  const { outputTokens, totalDurationMs, routerPreUpstreamMs, upstreamFirstByteMs } = item;
  if (outputTokens == null || !Number.isFinite(outputTokens) || outputTokens < 100
    || !Number.isFinite(totalDurationMs) || totalDurationMs < 0
    || routerPreUpstreamMs == null || !Number.isFinite(routerPreUpstreamMs) || routerPreUpstreamMs < 0
    || upstreamFirstByteMs == null || !Number.isFinite(upstreamFirstByteMs) || upstreamFirstByteMs < 0) return undefined;
  const durationMs = totalDurationMs - routerPreUpstreamMs - upstreamFirstByteMs;
  return durationMs >= 100 ? durationMs : undefined;
}

// 在 Vite 开发模式下，若未通过 Codey Bridge/Token 访问，自动注入 Mock 接口方便 UI 调试
let previewStorageCleanedIds = new Set<string>();
let previewStorageCancelledScanIds = new Set<string>();
const previewStorageScanStarts = new Map<string, number>();
const PREVIEW_STORAGE_SCAN_MS = 1_600;
const PREVIEW_STORAGE_STAGES = [
  "旧版本遗留数据", "Codex 临时文件", "更新安装包", "页面补丁缓存", "会话传输暂存", "启动配置备份",
  "诊断日志历史副本", "插件日志", "Codex 缓存", "Codex 应用缓存", "请求日志",
  "会话与索引核对", "已删除会话残留", "数据库空闲空间", "空间占用统计",
];
const PREVIEW_APP = `${"/Users/demo"}/Library/Application Support/Codex`;
const PREVIEW_HOME = "/Users/demo";
const PREVIEW_CONFIG = `${PREVIEW_HOME}/Library/Application Support/com.Codey.Codey`;
const PREVIEW_STATE = `${PREVIEW_HOME}/.codex-session-delete`;
const PREVIEW_CODEX = `${PREVIEW_HOME}/.codex`;
const previewStorageChildren = {
  "legacy-residues:session-backups": {
    title: "旧版会话删除备份", path: `${PREVIEW_CONFIG}/session-backups`, count: 1, countUnit: "个目录", sizeBytes: 545_259_520,
  },
  "legacy-residues:provider-sync-db": {
    title: "旧版供应商同步数据库备份", path: `${PREVIEW_CODEX}/backups_state/provider-sync`, count: 5, countUnit: "份备份", sizeBytes: 100_663_296,
  },
  "legacy-residues:codey-main": {
    title: "旧版 Codey 启动注入文件", path: `${PREVIEW_CODEX}/codey-main`, count: 1, countUnit: "个目录", sizeBytes: 2_097_152,
  },
  "rotated-logs:diagnostic": {
    title: "Codey 诊断日志轮转副本", path: PREVIEW_STATE, count: 2, countUnit: "个文件", sizeBytes: 20_971_520,
  },
  "rotated-logs:subagent-trace": {
    title: "子代理追踪归档", path: `${PREVIEW_CODEX}/codey-subagent-gate-v3`, count: 1, countUnit: "个文件", sizeBytes: 8_388_608,
  },
  "codex-caches:remote-catalogs": {
    title: "Codex 应用与插件目录缓存", path: `${PREVIEW_CODEX}/cache`, count: 4, countUnit: "项", sizeBytes: 8_598_323,
  },
  "deleted-sessions:history:thread_history_1.sqlite": {
    title: "线程历史中的已删除会话", path: `${PREVIEW_CODEX}/thread_history_1.sqlite`, count: 471, countUnit: "个会话", sizeBytes: 310_995_889,
  },
  "deleted-sessions:session-models": {
    title: "Codey 会话模型记录", path: `${PREVIEW_CODEX}/codey-session-models`, count: 1582, countUnit: "个文件", sizeBytes: 164_323,
  },
  "deleted-sessions:plans": {
    title: "Codex 计划文件", path: `${PREVIEW_CODEX}/plans`, count: 2, countUnit: "个目录", sizeBytes: 33_418,
  },
  "database-space:thread_history_1.sqlite": {
    title: "thread_history_1.sqlite", path: `${PREVIEW_CODEX}/thread_history_1.sqlite`, count: 1, countUnit: "个数据库", sizeBytes: 594_923_520,
  },
  "database-space:state_5.sqlite": {
    title: "state_5.sqlite", path: `${PREVIEW_CODEX}/state_5.sqlite`, count: 1, countUnit: "个数据库", sizeBytes: 12_394_496,
  },
  "codex-temp:arg0": {
    title: "已退出进程的命令别名目录", path: `${PREVIEW_CODEX}/tmp/arg0`, count: 80, countUnit: "个目录", sizeBytes: 0,
  },
  "codex-temp:temp-git": {
    title: "临时 Git 克隆目录", path: `${PREVIEW_CODEX}/.tmp`, count: 43, countUnit: "个目录", sizeBytes: 0,
  },
  "codex-app-cache:render-cache": {
    title: "渲染与组件缓存", path: PREVIEW_APP, count: 11, countUnit: "个目录", sizeBytes: 58_457_406,
  },
  "codex-app-cache:old-logs": {
    title: "7 天前的应用日志", path: `/Users/demo/Library/Logs/com.openai.codex`, count: 6, countUnit: "项", sizeBytes: 9_437_184,
  },
} as const;
type PreviewStorageChildId = keyof typeof previewStorageChildren;

function previewStorageGroup(
  id: string,
  group: "recommended" | "manual",
  category: string,
  title: string,
  sourceLabel: string,
  basis: string,
  impact: string,
) {
  const children = (Object.keys(previewStorageChildren) as PreviewStorageChildId[])
    .filter((childId) => childId.startsWith(`${id}:`) && !previewStorageCleanedIds.has(childId))
    .map((childId) => ({ id: childId, ...previewStorageChildren[childId] }));
  if (children.length === 0) return false as const;
  return {
    id, group, category, title, sourceLabel, basis, impact,
    count: children.length,
    countUnit: "项",
    sizeBytes: children.reduce((sum, child) => sum + child.sizeBytes, 0),
    showSize: true,
    selectable: true,
    defaultSelected: group === "recommended",
    paths: children.map((child) => ({ path: child.path, sizeBytes: child.sizeBytes, note: child.title })),
    pathsTruncatedCount: 0,
    children,
  };
}

function previewStorageOverview(cleanable: Array<{ path: string; sizeBytes: number }>) {
  const roots = [
    {
      id: "codex-home", label: "Codex 数据目录", path: PREVIEW_CODEX,
      entries: [
        ["thread_history_1.sqlite", "Codex 线程历史数据库", 1_408_249_152, 3, false],
        ["backups_state", "Codex 与 Codey 维护备份", 101_711_872, 42, true],
        ["sessions", "会话正文", 96_468_992, 412, true],
        ["computer-use", "Computer Use 组件", 68_157_440, 1_204, true],
        ["plugins", "已安装的 Codex 插件", 66_060_288, 2_310, true],
        [".tmp", "Codex 临时文件", 39_845_888, 980, true],
        ["state_5.sqlite", "Codex 状态数据库", 20_447_232, 3, false],
        ["codey-subagent-gate-v3", "Codey 子代理状态", 14_680_064, 70, true],
        ["cache", "Codex 远端目录缓存", 8_598_323, 4, true],
        ["codey-main", undefined, 2_097_152, 9, true],
      ] as const,
      otherEntriesCount: 61, otherEntriesBytes: 14_155_776,
    },
    {
      id: "codey-config", label: "Codey 配置目录", path: PREVIEW_CONFIG,
      entries: [
        ["session-backups", "旧版会话删除备份", 545_259_520, 227, true],
        ["updates", "Codey 更新安装包", 66_724_349, 3, true],
        ["notification-outbox.sqlite3", "通知发送队列", 532_480, 2, false],
        ["config.json", "Codey 配置", 55_861, 1, false],
      ] as const,
      otherEntriesCount: 18, otherEntriesBytes: 1_310_720,
    },
    {
      id: "codey-state", label: "Codey 状态目录", path: PREVIEW_STATE,
      entries: [
        ["codey.log.1", "Codey 诊断日志", 10_485_760, 1, false],
        ["codey.log.2", "Codey 诊断日志", 10_485_760, 1, false],
        ["renderer-patch-cache", "页面补丁缓存", 20_971_520, 38, true],
        ["route-requests.sqlite3", "本地请求日志", 8_388_608, 3, false],
        ["codey.log", "Codey 诊断日志", 6_291_456, 1, false],
      ] as const,
      otherEntriesCount: 14, otherEntriesBytes: 262_144,
    },
    {
      id: "codex-app", label: "Codex 应用数据目录", path: PREVIEW_APP,
      entries: [
        ["artifact-sessions", "产物运行环境", 232_783_872, 1_420, true],
        ["component_crx_cache", "组件下载缓存", 35_651_584, 12, true],
        ["Default", "浏览器配置与缓存", 30_408_704, 640, true],
        ["WasmTtsEngine", "浏览器组件", 24_117_248, 9, true],
        ["GraphiteDawnCache", "渲染缓存", 13_631_488, 40, true],
      ] as const,
      otherEntriesCount: 48, otherEntriesBytes: 29_360_128,
    },
  ];
  return roots.map((root) => {
    const entries = root.entries
      .map(([name, description, sizeBytes, fileCount, isDir]) => {
        const path = `${root.path}/${name}`;
        const cleanableBytes = Math.min(
          sizeBytes,
          cleanable.filter((item) => item.path === path || item.path.startsWith(`${path}/`)).reduce((sum, item) => sum + item.sizeBytes, 0),
        );
        return { name, path, description, sizeBytes, fileCount, isDir, cleanableBytes };
      })
      .sort((a, b) => b.sizeBytes - a.sizeBytes);
    const totalBytes = entries.reduce((sum, entry) => sum + entry.sizeBytes, 0) + root.otherEntriesBytes;
    return {
      id: root.id, label: root.label, path: root.path, totalBytes,
      cleanableBytes: Math.min(totalBytes, cleanable.filter((item) => item.path.startsWith(root.path)).reduce((sum, item) => sum + item.sizeBytes, 0)),
      entries, otherEntriesCount: root.otherEntriesCount, otherEntriesBytes: root.otherEntriesBytes, incomplete: false,
    };
  });
}

if (import.meta.env.DEV) {
  if (!window.__codeyInvokeApi) {
    console.log("[Dev Mode] Auto-injecting Codey Mock API");
    const previewClientPlatform =
      new URLSearchParams(window.location.search).get("platform") === "windows"
        ? "windows"
        : new URLSearchParams(window.location.search).get("platform") === "linux"
          ? "linux"
          : "macos";
    let previewLaunchId = `preview-${Date.now()}`;
    const previewOlem = new URLSearchParams(window.location.search).get("olem");
    const externalOlem = previewOlem === "external" || new URLSearchParams(window.location.search).has("externalOlem");
    const changedOlem = previewOlem === "local-changed";
    const changedOlemMessage = "本地 Olem 文件已更改，请重新验证后使用";
    let previewOlemStatus: OlemStatus = {
      userConfigured: externalOlem || previewOlem === "conflict" || previewOlem === "project",
      externalServerEnabled: externalOlem,
      externalOlem: externalOlem || previewOlem === "project",
      externalHooks: externalOlem,
      serverId: externalOlem ? "my-olem" : previewOlem === "conflict" || previewOlem === "project" ? "olem" : undefined,
      projectName: previewOlem === "project" ? "demo" : undefined,
      detectionFailed: previewOlem === "unknown",
      unsupported: previewOlem === "unsupported",
      available: !["missing", "install-error", "unsupported"].includes(previewOlem ?? ""),
      version: ["missing", "install-error", "unsupported"].includes(previewOlem ?? "") ? undefined : previewOlem === "outdated" ? "1.2.2" : "1.2.3",
      runningVersion: previewOlem === "outdated" ? "1.2.2" : undefined,
      latestVersion: previewOlem === "outdated" ? "1.2.3" : undefined,
    };
    let previewOlemOperation: { kind: "install" | "check"; version?: string; pollsRemaining: number } | null = null;
    const localPath = previewClientPlatform === "windows" ? "C:\\Users\\Demo\\AppData\\Local\\olem\\bin\\olem.exe" : "/Users/demo/.local/bin/olem";
    const exampleLocal = { path: localPath, version: "0.2.0", sha256: "a".repeat(64) };
    const localPreview = new URLSearchParams(window.location.search).get("localOlem");
    const manualPath = previewClientPlatform === "windows" ? "C:\\Program Files\\Olem\\olem.exe" : "/opt/homebrew/bin/olem";
    const olderPath = "/usr/local/bin/olem";
    const unknownPath = "/Users/demo/Tools/olem";
    const checkedVersions: Record<string, LocalOlemVersion> = {};
    let pickedLocal = false;
    let previewLocalActive: Config["olemLocal"] = previewOlem === "local" ? exampleLocal : null;
    let previewOlemActive = previewOlem === "outdated" || Boolean(previewLocalActive);
    let previewOlemStartupError = changedOlem ? changedOlemMessage : null;
    let externalOlemChanged = false;
    let launchOlemEnabled = previewOlemActive || changedOlem;
    let launchOlemLocal = changedOlem ? exampleLocal : previewLocalActive;
    const previewOlemRestartRequired = () => externalOlemChanged
      || previewConfig.olemEnabled !== launchOlemEnabled
      || (launchOlemEnabled && (previewConfig.olemLocal?.path !== launchOlemLocal?.path
        || previewConfig.olemLocal?.sha256 !== launchOlemLocal?.sha256));
    let previewInjectionMode = new URLSearchParams(window.location.search).get("injection") === "none"
      ? "" : "cli";
    const configRepairPreview = new URLSearchParams(window.location.search).get("configRepair");
    let previewConfigLoadFailed = configRepairPreview === "load-failure";
    const previewEndpoints = {
      primary: "https://primary.example.invalid/v1",
      backup: "https://backup.example.invalid/v1",
      feishu: "https://webhook.example.invalid/feishu/preview-only",
      wecom: "https://webhook.example.invalid/wecom/preview-only?key=preview",
      ntfy: "https://ntfy.example.invalid",
    } as const;
    const previewOfficialRouteName = (index: number) => `官方账号${index}`;
    const previewAccountRouteIndex = (account: OfficialAccount) => {
      const value = (account.routeName ?? account.routeShortName ?? "").trim();
      const digits = value.startsWith("官方账号")
        ? value.slice("官方账号".length)
        : value.startsWith("官")
          ? value.slice(1)
          : "";
      const index = Number.parseInt(digits, 10);
      return Number.isInteger(index) && index > 0 ? index : null;
    };
    // 与后端保持一致：还没有名称的账号补上当前最小编号，已有名称保持不动。
    const previewEnsureGeneratedRouteSettings = () => {
      const used = new Set<number>();
      const usedShortNames = new Set(previewOfficialAccounts.map((account) => account.routeShortName?.trim()).filter(Boolean));
      for (const account of previewOfficialAccounts) {
        const index = previewAccountRouteIndex(account);
        if (index !== null) used.add(index);
      }
      for (const account of [...previewOfficialAccounts].sort((left, right) => left.addedAt - right.addedAt)) {
        if (account.routeName !== undefined && account.routeShortName?.trim()) continue;
        let index = 1;
        while (used.has(index)) index += 1;
        used.add(index);
        account.routeName ??= previewOfficialRouteName(index);
        if (!account.routeShortName?.trim()) {
          let shortName = fallbackRouteShortName(account.routeName) || `官${index}`;
          let suffix = 1;
          while (usedShortNames.has(shortName)) shortName = `官${suffix++}`;
          account.routeShortName = shortName;
          usedShortNames.add(shortName);
        }
      }
    };
    let previewConfig: Config = {
      settingsRevision: 0,
      codeyUpdatePolicy: "stable",
      localRouterEnabled: true,
      routeRequestLog: {
        enabled: true,
        backend: "sqlite",
        queueCapacity: 8192,
        batchSize: 256,
        flushIntervalMs: 1000,
        shutdownFlushTimeoutMs: 1500,
        sampleRatePerMillion: 1_000_000,
        maxFileBytes: 134_217_728,
        retainedFiles: 7,
        retentionDays: 30,
      },
      streamMaxRetries: 5,
      streamRetryStatusCodes: [],
      activeProfileId: "primary",
      initialRouteImportCompleted: true,
      profiles: [
        {
          id: "primary",
          enabled: true,
          name: "主力代理 (ChatGPT)",
          shortName: "主",
          baseUrl: previewEndpoints.primary,
          apiKey: "preview-route-primary-key",
          upstreamProtocol: "openaiResponses",
          authMode: "apiKey",
          apiKeyConfigured: true,
          clearApiKey: false,
          sourceProviderId: "primary",
          officialAccount: false,
          supportsRemoteCompaction: false,
          supportsNativeWebSearch: false,
          supportsAutoReview: false,
        },
        {
          id: "backup",
          enabled: true,
          name: "备用中转 (Claude)",
          shortName: "备",
          baseUrl: previewEndpoints.backup,
          apiKey: "preview-route-backup-key",
          upstreamProtocol: "openaiChatCompletions",
          authMode: "apiKey",
          apiKeyConfigured: true,
          clearApiKey: false,
          sourceProviderId: "backup",
          officialAccount: false,
          supportsRemoteCompaction: false,
          supportsNativeWebSearch: false,
          supportsAutoReview: false,
        },
      ],
      webhook: {
        channels: [
          {
            id: "preview-feishu",
            kind: "feishu" as const,
            enabled: true,
            url: previewEndpoints.feishu,
            urlConfigured: true,
            clearUrl: false,
            botToken: "",
            botTokenConfigured: false,
            clearBotToken: false,
            contextToken: "",
            contextTokenConfigured: false,
            clearContextToken: false,
            chatId: "",
          },
          {
            id: "preview-wecom",
            kind: "wecom" as const,
            enabled: true,
            url: previewEndpoints.wecom,
            urlConfigured: true,
            clearUrl: false,
            botToken: "",
            botTokenConfigured: false,
            clearBotToken: false,
            contextToken: "",
            contextTokenConfigured: false,
            clearContextToken: false,
            chatId: "",
          },
          {
            id: "preview-telegram",
            kind: "telegram" as const,
            enabled: false,
            url: "",
            urlConfigured: false,
            clearUrl: false,
            botToken: "",
            botTokenConfigured: true,
            clearBotToken: false,
            contextToken: "",
            contextTokenConfigured: false,
            clearContextToken: false,
            chatId: "preview-chat-id",
          },
          {
            id: "preview-ntfy",
            kind: "ntfy" as const,
            enabled: true,
            url: previewEndpoints.ntfy,
            urlConfigured: true,
            clearUrl: false,
            botToken: "",
            botTokenConfigured: false,
            clearBotToken: false,
            contextToken: "",
            contextTokenConfigured: false,
            clearContextToken: false,
            chatId: "preview-ntfy-topic",
          },
        ],
      },
      promptOptimization: {
        enabled: true,
        mode: "codeyRoute",
        baseUrl: previewEndpoints.primary,
        apiKey: "preview-prompt-optimization-key",
        apiKeyConfigured: true,
        clearApiKey: false,
        model: "primary/provider-fast-coder",
        upstreamProtocol: "openaiResponses",
        instruction: "",
      },
      codexAppPath: "/Applications/ChatGPT.app",
      userScripts: [],
      selectedModelsByProvider: {
        openai: previewOfficialModels.map((model) => model.slug),
        primary: ["provider-fast-coder", "claude-sonnet-4-5"],
        backup: ["claude-sonnet-4-5", "claude-opus-4-1"],
      },
      modelContextByProvider: {},
      modelReasoningEffortsByProvider: {},
      manualThirdPartyModelsByProvider: {
        primary: ["provider-fast-coder"],
      },
      declaredOfficialModelsByProvider: {} as Record<string, string[]>,
      upstreamModelsByProvider: {
        primary: previewUpstreamModels,
        backup: ["claude-sonnet-4-5", "claude-opus-4-1"],
      },
      defaultModel: "primary/provider-fast-coder",
      slimCodexPet: true,
      gpuLaunchMode: "off" as const,
      codexLaunchProxy: "",
      olemEnabled: launchOlemEnabled,
      olemLocal: launchOlemLocal,
      subagentOptimization: false,
      scopeGuard: false,
      subagentModel: "gpt-5.6-terra",
      subagentReasoningEffort: "medium",
      subagentRoles: {
        codey_explorer: { enabled: true, model: "gpt-5.6-sol", reasoningEffort: "medium" },
        codey_worker: { enabled: true, model: "provider-fast-coder", reasoningEffort: "medium" },
        codey_reviewer: {
          enabled: true,
          model: "backup/claude-sonnet-4-5",
          reasoningEffort: "high",
        },
        default: { enabled: true, model: "gpt-5.6-sol", reasoningEffort: "medium" },
      },
      miscModel: "",
      hideFullAccessWarning: false,
      showAccountUsageInHeader: true,
    };
    let previewOfficialAccounts: OfficialAccount[] = [
      { id: "acct_preview_1", email: "preview@example.com", planType: "pro", accountId: "acct_preview_1", addedAt: 1_757_000_000, isDefault: true, siwcStatus: "active" },
      { id: "acct_preview_2", email: "backup@example.com", planType: "plus", accountId: "acct_preview_2", addedAt: 1_757_100_000, isDefault: false, routeName: "备用官方线路", routeShortName: "备2", siwcStatus: "invalid", siwcInvalidReason: "官方直连授权已被撤销，需要重新授权" },
      // 预览失效账号：卡片标红、隐藏切换默认入口，额度显示失效原因。
      { id: "acct_preview_3", email: "blocked@example.com", planType: "plus", accountId: "acct_preview_3", addedAt: 1_757_200_000, isDefault: false, invalid: true, invalidReason: "官方已撤销该账号的登录凭据，需要重新添加账号" },
    ];
    let previewOfficialLoginPolls = 0;
    // 预览重置次数：每次各有过期时间，奇数种子的最近一次在 18 小时内过期。
    const previewResetCredits = (fetchedAt: number, availableCount: number, expiringSoon: boolean) => {
      const expiresAt = Array.from({ length: availableCount }, (_, index) =>
        fetchedAt + (expiringSoon && index === 0 ? 6 * 3600 : (index + 1) * 5 * 86400));
      return { availableCount, nextExpiresAt: expiresAt[0], expiresAt };
    };
    const previewDefaultOfficialAccountId = () => previewOfficialAccounts.find((account) => account.isDefault)?.id ?? null;
    const previewOfficialProviderId = (account: { id: string }) =>
      `codey-official-account-${account.id.replace(/[^A-Za-z0-9_-]/g, "-")}`;
    // 预览配置与启动派生保持一致：每个账号一条官方线路，默认账号排在最前。
    const previewDeriveOfficialProfiles = () => {
      previewEnsureGeneratedRouteSettings();
      // 编号按全部账号的添加顺序计算；失效账号不生成线路，也不会让其余线路改号。
      const addedOrder = new Map([...previewOfficialAccounts]
        .sort((left, right) => left.addedAt - right.addedAt)
        .map((account, index) => [account.id, index + 1]));
      const enabled = new Map(previewConfig.profiles.map((profile) => [profile.id, profile.enabled]));
      const defaultId = previewDefaultOfficialAccountId();
      const ordered = previewOfficialAccounts
        .filter((account) => !account.invalid)
        .sort((left, right) => {
          const leftDefault = left.id === defaultId ? 1 : 0;
          const rightDefault = right.id === defaultId ? 1 : 0;
          return rightDefault - leftDefault || left.addedAt - right.addedAt;
        });
      const officialProfiles: Profile[] = ordered.map((account) => {
        // 默认名称按添加顺序编号，和默认账号排在最前的显示顺序无关。
        const index = addedOrder.get(account.id)!;
        const id = previewOfficialProviderId(account);
        return {
          id,
          enabled: enabled.get(id) ?? true,
          name: account.routeName ?? previewOfficialRouteName(index),
          shortName: account.routeShortName || fallbackRouteShortName(account.routeName ?? previewOfficialRouteName(index)),
          baseUrl: account.baseUrl ?? "",
          apiKey: "",
          upstreamProtocol: "official",
          authMode: "officialAccount",
          apiKeyConfigured: false,
          clearApiKey: false,
          officialAccount: true,
          officialAccountId: account.id,
          officialSiwc: account.siwcStatus === "active",
          supportsRemoteCompaction: false,
          supportsWebsockets: true,
          supportsNativeWebSearch: true,
          supportsAutoReview: true,
          upstreamProxy: account.upstreamProxy ?? "",
          maxConcurrency: account.maxConcurrency ?? 0,
        };
      });
      previewConfig = {
        ...previewConfig,
        profiles: [
          ...officialProfiles,
          ...previewConfig.profiles.filter(
            (profile) => profile.authMode !== "officialAccount",
          ),
        ],
        selectedModelsByProvider: {
          ...previewConfig.selectedModelsByProvider,
          ...Object.fromEntries(
            officialProfiles.map((profile) => [
              profile.id,
              previewConfig.selectedModelsByProvider?.[profile.id] ?? previewOfficialModels.map((model) => model.slug),
            ]),
          ),
        },
      };
    };
    previewDeriveOfficialProfiles();
    let previewModelState: ModelState = {
      officialModels: previewOfficialModels.map((model) => ({
        ...model,
        supported: includesModelId(previewUpstreamModels, model.slug),
      })),
      officialModelIds: previewOfficialModels.map((model) => model.slug),
      thirdPartyModels: ["provider-fast-coder", "claude-sonnet-4-5"],
      manualThirdPartyModels: ["provider-fast-coder"],
      upstreamModels: previewUpstreamModels,
      defaultModel: "gpt-5.6-sol",
    };
    const activePreviewProfile = () =>
      previewConfig.profiles.find(
        (profile) => profile.id === previewConfig.activeProfileId,
      ) || previewConfig.profiles[0];
    /// 与后端模板一致：GPT 系列模板额外开放 max/ultra，6.3 Astra 额外开放 persistent，其余模型使用基础档位。
    const previewReasoningEffortTemplate = (profile: Profile, model: string) => {
      const alias = routeModelAlias(profile, model);
      const upstream = alias.slice(alias.lastIndexOf("/") + 1);
      const base = ["low", "medium", "high", "xhigh"];
      if (modelIdsEqual("gpt-6.3-astra", upstream)) {
        return [...base, "max", "ultra", "persistent"];
      }
      const key = upstream.trim().toLowerCase();
      const family = key.slice(key.lastIndexOf("-") + 1);
      return key.startsWith("gpt-") && ["astra", "sol", "terra", "luna"].includes(family)
        ? [...base, "max", "ultra"]
        : base;
    };
    const previewThirdPartyModelMetadata = (profile: Profile, models: string[]) => {
      const providerId = routeProviderId(profile);
      return models.map((model) => {
        const declared: import("../App.types").ModelReasoningEffort[] = Object.entries(
          previewConfig.modelReasoningEffortsByProvider?.[providerId] ?? {},
        ).find(([name]) => modelIdsEqual(name, model))?.[1] ?? [];
        const autoSupportedReasoningEfforts = previewReasoningEffortTemplate(profile, model);
        const supportedReasoningEfforts = declared.length
          ? uniqueModelIds(declared.map((effort) => effort.value))
          : autoSupportedReasoningEfforts;
        return {
          slug: model,
          supportedReasoningEfforts,
          autoSupportedReasoningEfforts,
          reasoningEfforts: declared,
          defaultReasoningEffort:
            supportedReasoningEfforts.find((effort) => effort === "low") ??
            supportedReasoningEfforts[0] ??
            "low",
        };
      });
    };
    const previewProviderStatus = (): ProviderStatus => {
      const profile = activePreviewProfile();
      return {
        changed: false,
        provider: {
          id: profile ? routeProviderId(profile) : "openai",
          name: profile?.name || "OpenAI 官方直登",
          official: profile?.authMode === "officialAccount",
          baseUrl: profile?.baseUrl || "",
        },
      };
    };
    const previewModelStateForProfile = (profile: Profile): ModelState => {
      const providerId = routeProviderId(profile);
      const official = profile.authMode === "officialAccount";
      const upstream = previewConfig.upstreamModelsByProvider[providerId] || [];
      const selected = previewConfig.selectedModelsByProvider[providerId] || [];
      const manual = previewConfig.manualThirdPartyModelsByProvider[providerId] || [];
      const selectableOfficial = previewOfficialModels.filter(
        (model) => official && (selected.length === 0 || includesModelId(selected, model.slug)),
      );
      const thirdPartyModels = official ? [] : selected;
      const requestedDefault = previewConfig.defaultModel;
      const defaultModel =
        [
          ...selectableOfficial.map((model) => model.slug),
          ...thirdPartyModels,
        ].find(
          (model) =>
            Boolean(requestedDefault) &&
            modelIdsEqual(routeModelAlias(profile, model), requestedDefault),
        ) ||
        selectableOfficial[0]?.slug ||
        thirdPartyModels[0] ||
        "";
      return {
        officialModels: official ? previewOfficialModels.map((model) => ({
          ...model,
          supported: selected.length === 0 || includesModelId(selected, model.slug),
        })) : [],
        officialModelIds: previewOfficialModels.map((model) => model.slug),
        thirdPartyModels,
        manualThirdPartyModels: manual.filter((model) =>
          includesModelId(thirdPartyModels, model),
        ),
        upstreamModels: official ? [] : upstream,
        syncedUltrafastModels: official && !profile.officialSiwc ? ["gpt-6-astra"] : [],
        thirdPartyModelMetadata: official
          ? []
          : previewThirdPartyModelMetadata(profile, thirdPartyModels),
        defaultModel,
      };
    };
    const refreshPreviewModelState = () => {
      const profile = activePreviewProfile();
      if (profile) previewModelState = previewModelStateForProfile(profile);
    };
    const previewRouteRequestLogs = Array.from({ length: 47 }, (_, index) => {
      // 预览里按线路区分官方与第三方请求，官方请求额外带上账号，方便核对
      // 请求日志的账号筛选和分账号统计。
      const account = index % 3 === 2
        ? previewOfficialAccounts[index % previewOfficialAccounts.length]
        : null;
      const primary = account == null && index % 3 !== 1;
      const failed = index % 9 === 4;
      const protocol = (["sse", "ws", "http"] as const)[index % 3];
      const inputTokens = 1_200 + index * 137;
      const outputTokens = failed ? undefined : 240 + index * 29;
      const cachedInputTokens = index % 4 === 0 ? 640 + index * 11 : undefined;
      const codexSessionIsParent = index % 8 === 0;
      // 缺少路由前置或上游首包计时的记录保持未知；下游内容延迟不参与速度计算。
      const missingRouterTiming = index % 11 === 7;
      const missingUpstreamTiming = index % 11 === 8;
      const buffered = index === 0;
      const ttftMs = failed ? undefined : 190 + index * 13;
      const downstreamFirstContentMs = failed ? undefined : buffered ? 112_374 : 215 + index * 14;
      const totalDurationMs = buffered ? 112_480 : failed ? 1_640 + index * 31 : 2_350 + index * 91;
      const routerPreUpstreamMs = failed || missingRouterTiming ? undefined : buffered ? 23 : 12 + index;
      const upstreamFirstByteMs = failed || missingUpstreamTiming ? undefined : buffered ? 1_992 : 190 + index * 13;
      const recordedOutputTokens = buffered ? 18_728 : outputTokens;
      const outputDurationMs = eligiblePreviewOutputDurationMs({
        outputTokens: recordedOutputTokens, totalDurationMs, routerPreUpstreamMs, upstreamFirstByteMs,
      });
      return {
        requestId: `preview-request-${String(index + 1).padStart(4, "0")}`,
        traceId: `preview-trace-${String(index + 1).padStart(4, "0")}`,
        codexSessionId: index % 10 === 9
          ? null
          : `preview-${codexSessionIsParent ? "parent-" : ""}session-${String(index + 1).padStart(4, "0")}`,
        codexSessionIsParent,
        timestampUnixMs: Date.now() - index * 83_000,
        provider: account ? previewOfficialProviderId(account) : primary ? "primary" : "backup",
        providerName: account ? account.routeName ?? "官方线路" : primary ? "主力代理 (ChatGPT)" : "备用中转 (Claude)",
        officialAccountId: account?.id,
        // 预览同时覆盖请求模型带线路前缀与不带前缀两种形态。
        requestedModel: account ? "gpt-5.6-sol" : primary ? "primary/provider-fast-coder" : "claude-sonnet-4-5",
        model: account ? "gpt-5.6-sol" : primary ? "provider-fast-coder" : "claude-sonnet-4-5",
        // 上游回报实际模型时可能一致、可能不同，失败请求则没有该字段。
        upstreamResponseModel: failed
          ? undefined
          : account
            ? "gpt-5.6-sol"
            : primary
              ? "deepseek/deepseek-v4.1-flash"
              : "claude-sonnet-4-5-20250929",
        reasoningEffort: (["low", "medium", "high"] as const)[index % 3],
        thinkingBudgetTokens: undefined,
        ttftMs,
        routerPreUpstreamMs,
        upstreamFirstByteMs,
        downstreamFirstContentMs,
        upstreamHeaderMs: 120 + index * 8,
        totalDurationMs,
        outputTokensPerSecond: recordedOutputTokens != null && outputDurationMs != null
          ? recordedOutputTokens * 1_000 / outputDurationMs : undefined,
        queueDelayMs: index % 5,
        inputTokens: failed ? undefined : inputTokens,
        outputTokens: recordedOutputTokens,
        cachedInputTokens: failed ? undefined : cachedInputTokens,
        cacheCreationInputTokens: undefined,
        reasoningOutputTokens: recordedOutputTokens ? Math.floor(recordedOutputTokens / 4) : undefined,
        totalTokens: failed ? undefined : inputTokens + (recordedOutputTokens ?? 0),
        usageReported: !failed,
        usageUnavailableReason: failed ? "upstream_error" : undefined,
        requestProtocol: protocol,
        upstreamTransport: protocol === "sse" ? "http_sse" : protocol,
        requestKind: "responses",
        status: failed ? "failed" : "succeeded",
        statusCode: failed ? 502 : 200,
        upstreamStatusCode: failed ? 429 : 200,
        errorCode: failed ? "upstream_rate_limited" : undefined,
        upstreamErrorSummary: failed
          ? "供应商额度不足，请稍后重试或切换备用线路（代码：rate_limit_exceeded）"
          : undefined,
        completionReason: failed ? undefined : "completed",
        routeDecision: index % 10 === 9 ? null : {
          settingsRevision: 42,
          reason: account ? "default_official" : primary ? "explicit_alias" : "session_binding",
          candidateCount: primary || account ? 1 : 2,
          historicalAlias: index === 0,
          defaultedModel: false,
          rejectedHint: index === 1 ? "model_not_enabled" : null,
          rejectedBinding: null,
        },
        upstreamAttempts: index % 10 === 9 ? [] : [
          ...(index === 0 ? [{
            sequence: 1, transport: "http_sse", trigger: "initial", startedMs: 23,
            durationMs: 50, headerMs: 45, statusCode: 400, outcome: "rejected", phase: "response_body",
          }] : []),
          {
            sequence: index === 0 ? 2 : 1,
            transport: protocol === "sse" ? "http_sse" : protocol,
            trigger: index === 0 ? "reasoning_repair" : "initial",
            startedMs: index === 0 ? 80 : 12 + index,
            durationMs: totalDurationMs - (index === 0 ? 80 : 12 + index),
            headerMs: 120 + index * 8,
            statusCode: failed ? 429 : 200,
            outcome: failed ? "rejected" : "succeeded",
            phase: failed ? "response_body" : "complete",
          },
        ],
        attemptsOmitted: 0,
        fallbackCount: failed ? 1 : 0,
        fallbackReason: failed ? "rate_limited" : undefined,
        upstreamAuthority: primary ? "primary.example.invalid" : "backup.example.invalid",
        upstreamRequestId: `upstream-preview-${index + 1}`,
        upstreamProtocol: primary ? "openaiResponses" : "openaiChatCompletions",
        protocolBridge: primary ? undefined : "chat_completions_to_responses",
        // 预览同时覆盖正常输入和上游空数组两种形态，便于核对诊断展示。
        requestInputState: "array",
        requestInputItems: 12 + index,
        requestHasPreviousResponseId: index % 3 === 0,
        requestBytes: 4_096 + index * 137,
        upstreamInputState: "array",
        upstreamInputItems: failed ? 0 : 12 + index,
        upstreamHasPreviousResponseId: index % 3 === 0,
        upstreamBytes: 4_096 + index * 137,
        firstByteSource: protocol === "http" ? "headers" : "stream",
        subagent: index % 6 === 0,
      };
    });

    const pluginPreviewMode = new URLSearchParams(window.location.search).get("plugins");
    const previewPlugins: CodeyPlugin[] = ["installed", "config-error", "config-invalid", "config-conflict", "config-values"].includes(pluginPreviewMode ?? "") ? [{
      id: "dev.codey.header-demo", name: "请求头示例", version: "0.1.0",
      logSizeBytes: 1572864,
      description: "演示独立插件的请求头扩展能力。", enabled: false, status: "disabled", restartRequired: false,
      configPath: "/preview/codey-plugins/installed/dev.codey.header-demo/config.json", capabilities: ["request.lifecycle.v1"],
      pluginDir: "/preview/codey-plugins/installed/dev.codey.header-demo", dataDir: "/preview/codey-plugins/installed/dev.codey.header-demo/data", logDir: "/preview/codey-plugins/installed/dev.codey.header-demo/logs",
    }] : [];
    const previewPluginLogTerminals = new Set<string>();
    const previewPluginPackage = {
      path: "/preview/header-demo.codey-plugin",
      sha256: "0123456789abcdef".repeat(4),
      manifest: {
        id: "dev.codey.header-demo",
        name: "请求头示例",
        version: "0.2.0",
        description: "演示独立插件的请求头扩展能力。",
        capabilities: ["request.lifecycle.v1", "request.lifecycle.auth"],
        headerNames: ["x-plugin-demo"],
      },
    };
    let pluginConfigContent = pluginPreviewMode === "config-invalid" ? '{ "value": ' : pluginPreviewMode === "config-values" ? JSON.stringify({
      _comments: {
        value: "请求头使用的文本。这里只能修改值，字段名和说明保留在配置文件中。",
        maxAttempts: "每轮最多尝试次数。达到次数或总时限时停止。",
        enabled: "是否启用此项功能。",
        rules: "按账号类型和模型分别设置参数。每项的说明显示在对应字段上方。",
        "rules.accountType": "账号类型，例如 pro、plus、go、team。",
        "rules.model": "本项对应的模型。",
        "rules.allowedStateLengths": "允许的 state 字节长度，可直接编辑整个数组。",
        notes: "多行文本会保留换行。",
      },
      value: "demo",
      maxAttempts: 10,
      enabled: true,
      rules: [
        { accountType: "pro", model: "gpt6", allowedStateLengths: [292] },
        { _comments: { model: "本项使用单独的模型说明。" }, accountType: "plus", model: "5.6", allowedStateLengths: [292, 300] },
      ],
      notes: "第一行\n第二行",
      optional: null,
      empty: [],
    }, null, 2) + "\n" : '{\n  "_comments": { "value": "请求头的值。" },\n  "value": "demo"\n}\n';
    let activePluginConfigContent: string | null = null;
    const pluginList = () => ({
      plugins: structuredClone(previewPlugins).map(plugin => ({
        ...plugin,
        restartRequired: plugin.enabled && (plugin.activeVersion !== plugin.version ||
          activePluginConfigContent === null || !pluginConfigBusinessValuesEqual(activePluginConfigContent, pluginConfigContent)),
      })),
      platform: previewClientPlatform,
      arch: "aarch64",
    });
    const configHash = async (text: string) => Array.from(new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text))), byte => byte.toString(16).padStart(2, "0")).join("");
    const extensionsPreview = createCodexExtensionsPreview(previewClientPlatform);
    const previewPackageUploads = new Map<string, { name: string; size: number; signature: string }>();
    window.__codeyInvokeApi = async (command, args) => {
      // Wait a tiny bit to simulate network delay
      await new Promise((resolve) => setTimeout(resolve, 300));

      if (command === "codex_extensions") return extensionsPreview(args?.request as Record<string, unknown>);

      if (command === "plugin_marketplace_status" || command === "repair_plugin_marketplace") {
        return {
          status: "ready", needsRepair: false,
          officialMarketplace: false, remoteMarketplace: true,
          remoteRegistered: true, managedConfigCompatible: true,
        };
      }

      if (command === "get_codey_plugin_host_info" || command === "validate_codey_plugin_config") {
        throw new Error("预览环境不提供真实宿主查询或配置预检查，请连接 Codey bridge。");
      }
      if (command === "list_codey_plugins") {
        const pluginPreview = new URLSearchParams(window.location.search).get("plugins");
        if (pluginPreview === "error") throw new Error("预览：插件列表暂时不可用，请稍后刷新。");
        return pluginList();
      }
      if (command === "set_codey_plugin_enabled" || command === "save_codey_plugin_config_file") {
        const plugin = previewPlugins.find(item => item.id === args?.pluginId);
        if (!plugin) throw new Error("预览：插件不存在");
        if (command === "set_codey_plugin_enabled") {
          if (typeof args.enabled !== "boolean") throw new Error("enabled 必须是布尔值");
          if (plugin.enabled === args.enabled) return pluginList();
          if (args.enabled) parsePluginConfigDocument(pluginConfigContent);
          plugin.enabled = args.enabled;
          plugin.status = plugin.enabled ? "enabled" : "disabled";
          plugin.activeVersion = plugin.enabled ? plugin.version : null;
          activePluginConfigContent = plugin.enabled ? pluginConfigContent : null;
        }
        else {
          const content = args?.content;
          if (typeof content !== "string") throw new Error("配置内容无效");
          parsePluginConfigDocument(content);
          if (pluginPreviewMode === "config-conflict") pluginConfigContent = '{"value":"external"}\n';
          const previous = pluginConfigContent;
          if (args.expectedSha256 !== await configHash(previous) || previous !== pluginConfigContent) {
            throw new Error("配置文件已被其他程序修改，请重新加载后再保存。");
          }
          pluginConfigContent = content;
          if (plugin.activeVersion === plugin.version) activePluginConfigContent = content;
        }
        return pluginList();
      }
      if (command === "uninstall_codey_plugin") {
        const index = previewPlugins.findIndex(item => item.id === args?.pluginId);
        if (index >= 0) previewPlugins.splice(index, 1);
        return pluginList();
      }
      if (command === "open_codey_plugin_directory") {
        const plugin = previewPlugins.find(item => item.id === args?.pluginId);
        if (!plugin) throw new Error("预览：插件不存在");
        return { status: "ok" };
      }
      if (command === "open_codey_plugin_logs") {
        const plugin = previewPlugins.find(item => item.id === args?.pluginId);
        if (!plugin) throw new Error("预览：插件不存在");
        if (previewPluginLogTerminals.has(plugin.id)) return { status: "already_open" };
        previewPluginLogTerminals.add(plugin.id);
        return { status: "ok" };
      }
      if (command === "clear_codey_plugin_logs") {
        const plugin = previewPlugins.find(item => item.id === args?.pluginId);
        if (!plugin) throw new Error("预览：插件不存在");
        if (args?.confirmed !== true) throw new Error("清除插件日志需要确认");
        plugin.logSizeBytes = 0;
        return pluginList();
      }
      if (command === "select_codey_plugin_package") return structuredClone(previewPluginPackage);
      if (command === "inspect_codey_plugin") {
        if (typeof args?.discardUpload === "string") {
          previewPackageUploads.delete(args.discardUpload);
          return { status: "ok" };
        }
        if (args?.upload) {
          const chunk = args.upload as { id?: string; name: string; offset: number; contentBase64: string; complete: boolean };
          if (typeof chunk.name !== "string" || !chunk.name.endsWith(".codey-plugin")) throw new Error("仅支持 .codey-plugin 安装包");
          const content = atob(chunk.contentBase64);
          const uploadId = chunk.id ?? crypto.randomUUID();
          const upload = chunk.id ? previewPackageUploads.get(chunk.id) : { name: chunk.name, size: 0, signature: content.slice(0, 4) };
          if (!upload || upload.name !== chunk.name || upload.size !== chunk.offset) throw new Error("插件包上传顺序无效，请重新检查");
          upload.size += content.length;
          if (upload.size > 64 * 1024 * 1024) throw new Error("插件包超过 64 MiB");
          previewPackageUploads.set(uploadId, upload);
          if (!chunk.complete) return { uploadId };
          if (upload.signature !== "PK\x03\x04") {
            previewPackageUploads.delete(uploadId);
            throw new Error("预览：ZIP 格式无效，请选择完整的插件包");
          }
          return { ...structuredClone(previewPluginPackage), path: `/preview/imports/${uploadId}.codey-plugin`, uploadId };
        }
        const path = typeof args?.path === "string" ? args.path.trim() : "";
        if (!path.endsWith(".codey-plugin")) throw new Error("请选择 .codey-plugin 安装包");
        return { ...structuredClone(previewPluginPackage), path };
      }
      if (command === "install_codey_plugin") {
        if (args?.sha256 !== previewPluginPackage.sha256) throw new Error("插件包在检查后发生变化，请重新检查");
        const installed = previewPlugins.find(item => item.id === previewPluginPackage.manifest.id);
        if (installed?.version === previewPluginPackage.manifest.version) throw new Error("仅允许安装更高版本；相同版本不可覆盖");
        if (installed) {
          installed.version = previewPluginPackage.manifest.version;
          installed.capabilities = [...previewPluginPackage.manifest.capabilities];
          installed.description = previewPluginPackage.manifest.description;
        } else {
          previewPlugins.push({
            id: previewPluginPackage.manifest.id,
            name: previewPluginPackage.manifest.name,
            version: previewPluginPackage.manifest.version,
            description: previewPluginPackage.manifest.description,
            enabled: false,
            status: "disabled",
            restartRequired: false,
            configPath: `/preview/codey-plugins/installed/${previewPluginPackage.manifest.id}/config.json`,
            capabilities: [...previewPluginPackage.manifest.capabilities],
            pluginDir: `/preview/codey-plugins/installed/${previewPluginPackage.manifest.id}`,
            dataDir: `/preview/codey-plugins/installed/${previewPluginPackage.manifest.id}/data`,
            logDir: `/preview/codey-plugins/installed/${previewPluginPackage.manifest.id}/logs`,
          });
        }
        return pluginList();
      }
      if (command === "get_codey_plugin_config_file") {
        if (pluginPreviewMode === "config-error") throw new Error("预览：配置文件暂时无法读取");
        const plugin = previewPlugins.find(item => item.id === args?.pluginId);
        if (!plugin) throw new Error("预览：插件不存在");
        return { pluginId: plugin.id, version: plugin.version, path: plugin.configPath, content: pluginConfigContent, sha256: await configHash(pluginConfigContent) };
      }

      if (command === "open_olem_repository") {
        window.open("https://github.com/SuperGness/olem", "_blank", "noopener,noreferrer");
        return { status: "ok" };
      }
      if (command === "discover_local_olem") {
        const selected = (args?.selected as Config["olemLocal"]) ?? previewConfig.olemLocal ?? null;
        const changed = changedOlem && selected?.sha256 === exampleLocal.sha256;
        const paths = localPreview === "multiple" ? [localPath, olderPath, unknownPath]
          : localPreview !== null || previewOlem?.startsWith("local") ? [localPath] : [];
        const versions: Record<string, LocalOlemVersion> = {};
        if (paths.includes(localPath) && localPreview !== "unknown" && localPreview !== "check-error") {
          const old = localPreview === "old";
          versions[localPath] = { version: old ? "0.1.13" : "0.2.0", compatible: !old, source: "binary" };
        }
        if (paths.includes(olderPath)) versions[olderPath] = { version: "0.1.13", compatible: false, source: "binary" };
        if (pickedLocal) versions[manualPath] = { version: "0.2.0", compatible: true, source: "binary" };
        Object.assign(versions, checkedVersions);
        if (selected && !changed) versions[selected.path] = { version: selected.version, compatible: true, source: "verified" };
        return {
          paths, versions, minimum: "0.1.14", before: "0.3.0", selected,
          selectedError: changed ? changedOlemMessage : null,
        };
      }
      if (command === "pick_local_olem") {
        pickedLocal = true;
        return manualPath;
      }
      if (command === "check_local_olem_version") {
        if (localPreview === "check-error") throw new Error("检查 Olem 版本超时，请重试");
        const path = String(args.path);
        const compatible = path !== olderPath && localPreview !== "old";
        const result: LocalOlemVersion = { version: compatible ? "0.2.0" : "0.1.13", compatible, source: "checked" };
        checkedVersions[path] = result;
        return result;
      }
      if (command === "verify_local_olem") {
        if (previewOlemStatus.userConfigured) throw new Error("请先处理外部配置");
        if (previewOlem === "local-error") throw new Error("本地 Olem 兼容性检查失败：缺少所需工具 olem_verify");
        if (changedOlem && args?.path === localPath) return { ...exampleLocal, sha256: "b".repeat(64) };
        return { ...exampleLocal, path: args?.path };
      }
      if (command === "remove_olem") {
        previewOlemStatus = {
          ...previewOlemStatus,
          available: false,
          version: undefined,
          latestVersion: undefined,
          runningVersion: undefined,
          installError: undefined,
        };
        return { ...previewOlemStatus };
      }
      if (command === "unmanage_olem") {
        externalOlemChanged = true;
        previewOlemStatus = {
          ...previewOlemStatus,
          userConfigured: false,
          externalServerEnabled: false,
          externalOlem: false,
          externalHooks: false,
          serverId: undefined,
          projectName: undefined,
        };
        return {
          configFiles: ["/preview/.codex/config.toml"],
          hooksFiles: [],
          restartRequired: true,
          status: { ...previewOlemStatus },
        };
      }
      if (command === "get_olem_status") {
        if (!previewOlemOperation) return { ...previewOlemStatus };
        const operation = previewOlemOperation;
        if (operation.pollsRemaining > 0) {
          operation.pollsRemaining -= 1;
          return {
            ...previewOlemStatus,
            installing: operation.kind === "install",
            checking: operation.kind === "check",
            downloadedBytes: operation.kind === "install" ? 280_000 : undefined,
            totalBytes: operation.kind === "install" ? 560_000 : undefined,
          };
        }
        previewOlemOperation = null;
        if (operation.kind === "install") {
          previewOlemStatus = {
            ...previewOlemStatus,
            available: true,
            version: operation.version ?? "1.2.3",
            latestVersion: undefined,
            installError: undefined,
          };
        } else {
          previewOlemStatus = {
            ...previewOlemStatus,
            latestVersion: previewOlemStatus.version === "1.2.2" ? "1.2.3" : undefined,
          };
        }
        return { ...previewOlemStatus, installing: false, checking: false };
      }
      if (previewConfig.olemLocal && (command === "check_olem_update" || (command === "install_olem" && args?.version))) {
        throw new Error("本地 Olem 请通过原安装渠道更新");
      }
      if (command === "check_olem_update") {
        if (previewOlem === "check-error") throw new Error("预览：Olem 更新检查失败");
        previewOlemOperation = { kind: "check", pollsRemaining: 1 };
        return { ...previewOlemStatus, checking: true };
      }
      if (command === "install_olem") {
        if (previewOlem === "install-error") throw new Error("预览：下载失败，请检查网络后重试");
        if (previewOlemStatus.unsupported) throw new Error("预览：当前系统或架构暂不支持 Olem");
        const version = typeof args?.version === "string" ? args.version : undefined;
        previewOlemOperation = { kind: "install", version, pollsRemaining: 1 };
        return { ...previewOlemStatus, installing: true, downloadedBytes: 0, totalBytes: 560_000 };
      }
      if (command === "query_olem_gain") {
        const mode = new URLSearchParams(window.location.search).get("olemGain");
        if (mode === "error") throw new Error("预览：Olem 统计暂时不可用");
        const empty = mode === "empty" || mode === "calls-only" || mode === "no-projects";
        return {
          noTrustedProjects: mode === "no-projects",
          toolCallError: mode === "partial-calls" ? "部分调用缺少工作目录和会话目录，未计入次数。" : undefined,
          toolCalls: mode === "no-history" || mode === "no-projects" ? null : mode === "empty" || mode === "savings-only"
            ? { explore: 0, apply: 0, impact: 0, verify: 0, codeMode: 0, exec: 0 }
            : { explore: 386, apply: 72, impact: 29, verify: 48, codeMode: 15, exec: 24 },
          projectCount: empty ? 0 : 6,
          eventCount: empty ? 0 : 1248,
          duplicateReadSavedBytes: empty ? 0 : 1499635,
          logSavedBytes: empty ? 0 : 3486781,
          incomplete: mode === "partial",
        };
      }
      if (command === "load_codey_config") {
        if (previewConfigLoadFailed) throw new Error("预览：配置路径不存在");
        return {
          config: previewConfig,
          modelState: previewModelState,
          startupError: undefined,
          officialAccountAvailable: previewOfficialAccounts.some(
            (account) => account.isDefault,
          ),
          providerStatus: previewProviderStatus(),
          olemStatus: previewOlemStatus,
        };
      }
      if (command === "runtime_status") {
        const activeNotificationChannelCount =
          previewConfig.webhook.channels.filter(
            (channel) =>
              channel.enabled &&
              (channel.kind === "telegram" || channel.kind === "wechatClaw"
                ? channel.botTokenConfigured &&
                  Boolean(channel.chatId.trim()) &&
                  (channel.kind !== "wechatClaw" ||
                    (channel.sessionStatus !== "expired" &&
                      channel.urlConfigured &&
                      channel.contextTokenConfigured))
                : channel.kind === "ntfy"
                  ? channel.urlConfigured && Boolean(channel.chatId.trim())
                  : channel.urlConfigured),
          ).length;
        return {
          running: true,
          appVersion: "0.2.0",
          codeyLaunchId: previewLaunchId,
          codexAppVersion: "26.601.21317",
          clientPlatform: previewClientPlatform,
          officialAccountAvailable: previewOfficialAccounts.some(
            (account) => account.isDefault,
          ),
          restartRequired: previewOlemRestartRequired(),
          restartInProgress: false,
          activeProfileId: previewConfig.activeProfileId,
          activeProfileName:
            previewConfig.profiles.find(
              (p) => p.id === previewConfig.activeProfileId,
            )?.name || "未命名代理",
          codexAppPath: previewConfig.codexAppPath,
          maintenance: {
            sessionStatus: "ready",
            sessionFilesFixed: 3,
            sqliteRowsUpdated: 7,
            ghostTasksPruned: 2,
            performanceStatus: "ready",
            performanceDetail: "Codex 启动成功",
            startupInjectionMode: previewInjectionMode,
          },
          injectionScripts: [
            {
              id: "bridge-helpers",
              name: "桥接辅助",
              source: "builtin",
              visibility: "internal",
              status: "effective",
              detail: "桥接函数可调用",
            },
            {
              id: "model-whitelist",
              name: "模型白名单",
              source: "builtin",
              visibility: "internal",
              status: "effective",
              detail: "模型目录已加载（5 个模型）",
            },
            {
              id: "pet-control-shield",
              name: "宠物控制精简",
              source: "builtin",
              visibility: "feature",
              status: "effective",
              detail: "宠物控制精简已启用",
            },
            {
              id: "security-warning-shield",
              name: "安全提示控制",
              source: "builtin",
              visibility: "feature",
              status: "inactive",
              detail: "控制器已就绪，当前屏蔽策略关闭",
            },
            {
              id: "settings-overlay-loader",
              name: "配置面板加载器",
              source: "builtin",
              visibility: "internal",
              status: "effective",
              detail: "配置面板按需加载器可用",
            },
            {
              id: "renderer-controls",
              name: "渲染器控制",
              source: "builtin",
              visibility: "internal",
              status: "effective",
              detail: "渲染器控制与按需加载 API 可用",
            },
          ],
          olemActive: previewOlemActive,
          olemStartupError: previewOlemStartupError,
          olemLocalActive: previewLocalActive,
          subagentOptimizationActive: previewConfig.subagentOptimization,
          notificationChannelsActive: activeNotificationChannelCount > 0,
          activeNotificationChannelCount,
        };
      }
      if (command === "list_official_accounts") {
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: true };
      }
      if (command === "refresh_official_account_routes") {
        previewDeriveOfficialProfiles();
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: true, config: previewConfig, modelState: previewModelState, restartRequired: false };
      }
      if (command === "start_official_account_login") {
        return { status: "wait", loginId: "preview-official-login", authUrl: "https://auth.openai.com/oauth/authorize?client_id=preview&state=preview", browserOpened: true };
      }
      if (command === "poll_official_account_login") {
        previewOfficialLoginPolls += 1;
        if (previewOfficialLoginPolls < 3) return { status: "wait" };
        previewOfficialLoginPolls = 0;
        const id = `acct_preview_${previewOfficialAccounts.length + 1}`;
        previewOfficialAccounts.push({ id, email: `user${previewOfficialAccounts.length + 1}@example.com`, planType: "plus", accountId: id, addedAt: Math.floor(Date.now() / 1000), isDefault: previewOfficialAccounts.length === 0 });
        previewDeriveOfficialProfiles();
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: true, config: previewConfig, modelState: previewModelState, restartRequired: false };
      }
      if (command === "cancel_official_account_login") {
        previewOfficialLoginPolls = 0;
        return { status: "ok" };
      }
      if (command === "import_current_codex_login") {
        return { status: "failed", message: "当前 Codex 没有 ChatGPT 官方账号登录，无法导入" };
      }
      if (command === "import_official_account_credential") {
        const credential = typeof args.credential === "string" ? args.credential.trim() : "";
        if (!credential) return { status: "failed", message: "请粘贴 Refresh Token 或 OAuth JSON" };
        if (credential.includes("invalid")) return { status: "failed", message: "Refresh Token 已被拒绝，请确认令牌仍然有效" };
        const id = `acct_preview_${previewOfficialAccounts.length + 1}`;
        previewOfficialAccounts.push({ id, email: `user${previewOfficialAccounts.length + 1}@example.com`, planType: "plus", accountId: id, addedAt: Math.floor(Date.now() / 1000), isDefault: previewOfficialAccounts.length === 0 });
        previewDeriveOfficialProfiles();
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: true, config: previewConfig, modelState: previewModelState, restartRequired: false };
      }
      if (command === "export_official_account_credential") {
        const account = previewOfficialAccounts.find((item) => item.id === args.accountId);
        if (!account) return { status: "failed", message: "未找到要导出的官方账号" };
        const fileName = `codey-official-${account.id}.json`;
        const content = JSON.stringify({
          email: account.email,
          accountId: account.accountId,
          planType: account.planType,
          auth: {
            auth_mode: "chatgpt",
            tokens: {
              access_token: `preview-access-${account.id}`,
              refresh_token: `preview-refresh-${account.id}`,
              account_id: account.accountId,
            },
          },
        }, null, 2);
        return { status: "ok", fileName, content };
      }
      if (command === "set_default_official_account") {
        const target = previewOfficialAccounts.find((account) => account.id === args.accountId);
        if (target?.invalid) {
          return { status: "failed", message: "该账号已失效，无法设为默认；请重新添加账号" };
        }
        for (const account of previewOfficialAccounts) account.isDefault = account.id === args.accountId;
        previewDeriveOfficialProfiles();
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: true, config: previewConfig, modelState: previewModelState, restartRequired: false };
      }
      if (command === "remove_official_account") {
        const removed = previewOfficialAccounts.find((account) => account.id === args.accountId);
        previewOfficialAccounts = previewOfficialAccounts.filter((account) => account.id !== args.accountId);
        if (removed?.isDefault && previewOfficialAccounts.length > 0) {
          previewOfficialAccounts[0].isDefault = true;
        }
        previewDeriveOfficialProfiles();
        const available = previewOfficialAccounts.some((account) => account.isDefault);
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: available, config: previewConfig, modelState: previewModelState, restartRequired: false, ...(removed?.isDefault && !available ? { warning: "当前没有默认官方账号，官方线路已停用" } : {}) };
      }
      if (command === "start_official_account_siwc") {
        return { status: "wait", loginId: `preview-siwc-login-${args.accountId}`, authUrl: "https://auth.openai.com/api/accounts/authorize?client_id=dynamic_agent_client&state=preview", browserOpened: true };
      }
      if (command === "poll_official_account_siwc") {
        previewOfficialLoginPolls += 1;
        if (previewOfficialLoginPolls < 3) return { status: "wait" };
        previewOfficialLoginPolls = 0;
        const target = previewOfficialAccounts.find((account) => `preview-siwc-login-${account.id}` === args.loginId)
          ?? previewOfficialAccounts.find((account) => account.siwcStatus === "invalid" || account.siwcStatus === "none" || !account.siwcStatus);
        if (target) {
          target.siwcStatus = "active";
          delete target.siwcInvalidReason;
        }
        previewDeriveOfficialProfiles();
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: true, config: previewConfig, modelState: previewModelState, restartRequired: false };
      }
      if (command === "cancel_official_account_siwc") {
        previewOfficialLoginPolls = 0;
        return { status: "ok" };
      }
      if (command === "remove_official_account_siwc") {
        const target = previewOfficialAccounts.find((account) => account.id === args.accountId);
        if (target) {
          target.siwcStatus = "none";
          delete target.siwcInvalidReason;
        }
        previewDeriveOfficialProfiles();
        return { status: "ok", accounts: previewOfficialAccounts, defaultAccountId: previewDefaultOfficialAccountId(), officialAccountAvailable: true, config: previewConfig, modelState: previewModelState, restartRequired: false };
      }
      if (command === "query_official_account_subscription") {
        const account = previewOfficialAccounts.find((item) => item.id === args.accountId);
        if (!account || account.invalid) return { status: "failed", message: "官方账号不可用" };
        const days = account.isDefault ? 24 : 5;
        return { status: "ok", subscriptionExpiresAt: Math.floor(Date.now() / 1000) + days * 86400 };
      }
      if (command === "query_official_account_usage") {
        const fetchedAt = Math.floor(Date.now() / 1000);
        const accountId = String(args.accountId || "default");
        // 失效账号不再请求官方接口，直接返回失效原因，供卡片显示。
        const account = previewOfficialAccounts.find((item) => item.id === accountId);
        if (account?.invalid) {
          return { status: "error", reason: "official_account_invalid", message: account.invalidReason || "账号已失效" };
        }
        // 预览模式按账号返回不同的额度，避免所有线路显示同一份数据。
        let seed = 0;
        for (const character of accountId) seed = (seed * 31 + character.charCodeAt(0)) % 60;
        // 默认账号同时返回 5 小时与每周两个窗口，其余账号只有每周窗口，覆盖两种排布。
        const primary = account?.isDefault
          ? { usedPercent: 10 + (seed % 40), windowMinutes: 300, resetsAt: fetchedAt + 3 * 3600 + 1500 }
          : undefined;
        return { status: "ok", fetchedAt, planType: account?.planType, primary, secondary: {
          usedPercent: 20 + seed, windowMinutes: 10080, resetsAt: fetchedAt + 3 * 86400,
        }, resetCredits: previewResetCredits(fetchedAt, 1 + (seed % 3), seed % 2 === 1) };
      }
      if (command === "query_route_request_logs" || command === "query_route_request_log_stats" || command === "query_route_request_log_models") {
        const page = Math.max(1, Number(args.page) || 1);
        const pageSize = Math.min(100, Math.max(1, Number(args.pageSize) || 20));
        const search = String(args.search || "").trim().toLocaleLowerCase();
        const provider = String(args.provider || "");
        const officialAccountId = String(args.officialAccountId || "");
        const model = String(args.model || "");
        const status = String(args.status || "");
        const protocol = String(args.protocol || "");
        const allTime = command === "query_route_request_log_stats" && args.allTime === true;
        const toUnixMs = allTime ? Date.now() : Number(args.toUnixMs) || Date.now();
        const fromUnixMs = allTime ? Math.min(toUnixMs, ...previewRouteRequestLogs.map((item) => item.timestampUnixMs)) : Number(args.fromUnixMs) || toUnixMs - 86_400_000;
        const filtered = previewRouteRequestLogs.filter((item) => {
          if (item.timestampUnixMs < fromUnixMs || item.timestampUnixMs >= toUnixMs) return false;
          if (args.requestId && item.requestId !== args.requestId) return false;
          if (args.sessionId && item.codexSessionId !== args.sessionId) return false;
          if (args.requestKind && item.requestKind !== args.requestKind) return false;
          if (provider && item.provider !== provider && item.providerName !== provider) return false;
          if (officialAccountId && item.officialAccountId !== officialAccountId) return false;
          if (args.unassignedOnly && item.officialAccountId) return false;
          if (model && item.model !== model && item.requestedModel !== model) return false;
          if (status && item.status !== status) return false;
          if (protocol && item.upstreamTransport !== protocol) return false;
          if (!search) return true;
          return [
            item.requestId,
            item.traceId,
            item.codexSessionId,
            item.provider,
            item.providerName,
            item.officialAccountId,
            item.requestedModel,
            item.model,
            item.upstreamAuthority,
            item.upstreamErrorSummary,
          ].some((value) => value?.toLocaleLowerCase().includes(search));
        });
        filtered.sort((left, right) => right.timestampUnixMs - left.timestampUnixMs || right.requestId.localeCompare(left.requestId));
        if (command === "query_route_request_log_models") {
          const models = [...new Set(filtered.map((item) => item.model ?? item.requestedModel))]
            .filter((model) => model && (!args.afterModel || model > String(args.afterModel))).sort();
          return { queryable: true, models: models.slice(0, 200), nextCursor: models.length > 200 ? models[199] : null };
        }
        if (command === "query_route_request_log_stats") {
          const aggregate = (rows: typeof filtered) => {
            const sum = (values: Array<number | null | undefined>) => {
              const known = values.filter((value): value is number => value != null);
              return known.length ? known.reduce((total, value) => total + value, 0) : null;
            };
            const total = rows.length;
            const succeededCount = rows.filter((item) => item.status === "succeeded").length;
            const durations = rows.map((item) => item.totalDurationMs);
            const ttfts = rows.map((item) => item.downstreamFirstContentMs ?? item.ttftMs).filter((value): value is number => value != null);
            const eligibleSpeeds = rows.filter((item) => eligiblePreviewOutputDurationMs(item) != null);
            const speedTokens = sum(eligibleSpeeds.map((item) => item.outputTokens));
            const speedDurationMs = sum(eligibleSpeeds.map((item) => eligiblePreviewOutputDurationMs(item)));
            return {
              total, succeededCount, failedCount: total - succeededCount, incompleteCount: 0, cancelledCount: 0,
              successRate: total ? succeededCount / total * 100 : null,
              avgDuration: total ? sum(durations)! / total : null,
              avgTtft: ttfts.length ? sum(ttfts)! / ttfts.length : null,
              avgOutputTokensPerSecond: speedTokens != null && speedDurationMs != null && speedDurationMs > 0 ? speedTokens * 1_000 / speedDurationMs : null,
              avgRouterPreUpstream: null, avgUpstreamHeader: null, avgUpstreamFirstByte: null,
              avgDownstreamFirstContent: ttfts.length ? sum(ttfts)! / ttfts.length : null, avgQueueDelay: null,
              inputTokensSum: sum(rows.map((item) => item.inputTokens)),
              outputTokensSum: sum(rows.map((item) => item.outputTokens)),
              totalTokensSum: sum(rows.map((item) => item.totalTokens)),
              cachedTokensSum: sum(rows.map((item) => item.cachedInputTokens)),
              usageReportedCount: rows.filter((item) => item.usageReported).length,
              totalTokensKnownCount: rows.filter((item) => item.totalTokens != null).length,
            };
          };
          const bucketMs = toUnixMs - fromUnixMs <= 7 * 86_400_000 ? 3_600_000 : Math.max(1, Math.ceil((toUnixMs - fromUnixMs) / (366 * 86_400_000))) * 86_400_000;
          const grouped = new Map<string, typeof filtered>();
          const buckets = new Map<number, typeof filtered>();
          const dailyBuckets = new Map<number, typeof filtered>();
          for (const item of filtered) {
            const key = args.groupBy === "provider" ? item.provider : args.groupBy === "status" ? item.status
              : args.groupBy === "protocol" ? item.upstreamTransport : args.groupBy === "request_kind" ? item.requestKind
              : args.groupBy === "session" ? item.codexSessionId ?? ""
              : args.groupBy === "official_account" ? item.officialAccountId ?? ""
              : item.model ?? item.requestedModel;
            const bucket = Math.floor(item.timestampUnixMs / bucketMs) * bucketMs;
            grouped.set(key, [...(grouped.get(key) ?? []), item]);
            buckets.set(bucket, [...(buckets.get(bucket) ?? []), item]);
            const day = Math.floor(item.timestampUnixMs / 86_400_000) * 86_400_000;
            if (args.includeDailyTrend === true) dailyBuckets.set(day, [...(dailyBuckets.get(day) ?? []), item]);
          }
          const groups = [...grouped].map(([key, rows]) => ({ key, ...aggregate(rows) })).sort((a, b) => (args.groupSort === "tokens" ? (b.totalTokensSum ?? -1) - (a.totalTokensSum ?? -1) : b.total - a.total) || a.key.localeCompare(b.key));
          return {
            status: "ok", backend: "sqlite", queryable: true, fromUnixMs, toUnixMs,
            ...aggregate(filtered), groups: groups.slice(0, 50), groupsTruncated: groups.length > 50, bucketMs,
            trend: [...buckets].sort(([a], [b]) => a - b).map(([timestampUnixMs, rows]) => ({ timestampUnixMs, ...aggregate(rows) })),
            ...(args.includeDailyTrend === true ? { dailyTrend: [...dailyBuckets].sort(([a], [b]) => a - b).map(([timestampUnixMs, rows]) => ({ timestampUnixMs, total: rows.length, totalTokensSum: aggregate(rows).totalTokensSum, totalTokensKnownCount: aggregate(rows).totalTokensKnownCount })) } : {}),
            recordingHealth: { enabled: true, active: true, sampleRatePerMillion: 1_000_000, pendingEntries: 0,
              accepted: previewRouteRequestLogs.length, entriesWritten: previewRouteRequestLogs.length,
              sampledOut: 0, droppedFull: 0, droppedClosed: 0, writeDropped: 0, writeFailures: 0, observerPanics: 0, writerPanics: 0, shutdownTimeouts: 0 },
          };
        }
        const cursor = args.cursor as { timestampUnixMs: number; requestId: string } | null;
        const remaining = args.cursorMode && cursor ? filtered.filter((item) => item.timestampUnixMs < cursor.timestampUnixMs
          || (item.timestampUnixMs === cursor.timestampUnixMs && item.requestId < cursor.requestId)) : filtered;
        const offset = args.cursorMode ? 0 : (page - 1) * pageSize;
        const items = remaining.slice(offset, offset + pageSize);
        const hasMore = remaining.length > offset + pageSize;
        const last = items[items.length - 1];
        const totalPages = Math.ceil(filtered.length / pageSize);
        return {
          status: "ok",
          backend: "sqlite",
          queryable: true,
          page,
          pageSize,
          total: filtered.length,
          totalPages,
          items, hasMore,
          nextCursor: hasMore && last ? { timestampUnixMs: last.timestampUnixMs, requestId: last.requestId } : null,
        };
      }
      if (command === "clear_route_request_logs") {
        const hadLogs = previewRouteRequestLogs.length > 0;
        previewRouteRequestLogs.length = 0;
        return {
          status: "ok",
          removedFileCount: hadLogs ? 1 : 0,
          removedFiles: hadLogs ? ["route-requests.sqlite3"] : [],
          recordingEnabled: true,
          recordingActive: true,
          recordingRestarted: true,
        };
      }
      if (command === "save_codey_config") {
        const incoming = args.config as Config;
        for (const profile of incoming.profiles) {
          const error = profile.authMode === "officialAccount"
            ? ""
            : validateThirdPartyRouteShortName(profile.shortName, incoming.profiles, profile.id);
          if (error) return { status: "failed", message: error };
          if (Array.from(profile.name.trim()).length > MAX_ROUTE_NAME_CHARACTERS) {
            return { status: "failed", message: `线路名最多 ${MAX_ROUTE_NAME_CHARACTERS} 个字符` };
          }
        }
        previewConfig = {
          ...incoming,
          profiles: incoming.profiles.map((profile) => ({
            ...profile,
            apiKey: profile.clearApiKey ? "" : profile.apiKey,
            apiKeyConfigured: !profile.clearApiKey && Boolean(profile.apiKey.trim()),
            clearApiKey: false,
          })),
          promptOptimization: {
            ...incoming.promptOptimization,
            apiKey: incoming.promptOptimization.clearApiKey
              ? ""
              : incoming.promptOptimization.apiKey,
            apiKeyConfigured:
              !incoming.promptOptimization.clearApiKey &&
              Boolean(incoming.promptOptimization.apiKey.trim()),
            clearApiKey: false,
          },
          settingsRevision: previewConfig.settingsRevision + 1,
        };
        refreshPreviewModelState();
        return {
          config: previewConfig,
          modelState: previewModelState,
          providerStatus: previewProviderStatus(),
          olemStatus: previewOlemStatus,
          restartRequired: previewOlemRestartRequired(),
        };
      }
      if (command === "sync_current_provider") {
        return {
          config: previewConfig,
          modelState: previewModelState,
          providerStatus: previewProviderStatus(),
          restartRequired: false,
        };
      }
      if (command === "delete_route" || command === "fetch_route_models" || command === "set_route_enabled") {
        const expectedRevision = Number(args.expectedRevision);
        if (expectedRevision !== previewConfig.settingsRevision) {
          return {
            status: "failed",
            message: "Codey 设置已被其他操作更新，请重新载入后再操作线路",
          };
        }
      }
      if (command === "set_route_enabled") {
        if (!previewConfig.localRouterEnabled) return { status: "failed", message: "本地路由已关闭，线路配置只读" };
        const routeId = String(args.routeId || "");
        const route = previewConfig.profiles.find((profile) => profile.id === routeId);
        if (!route) return { status: "failed", message: "找不到要更新的线路" };
        if (typeof args.enabled !== "boolean") return { status: "failed", message: "参数 enabled 无效" };
        const enabled = args.enabled;
        const profiles = previewConfig.profiles.map((profile) => profile.id === routeId ? { ...profile, enabled } : profile);
        previewConfig = {
          ...previewConfig,
          profiles,
          activeProfileId: profiles.find((profile) => profile.id === previewConfig.activeProfileId && profile.enabled !== false)?.id
            || profiles.find((profile) => profile.enabled !== false)?.id || previewConfig.activeProfileId,
          settingsRevision: previewConfig.settingsRevision + 1,
        };
        refreshPreviewModelState();
        return {
          status: "ok",
          config: previewConfig,
          modelState: previewModelState,
          providerStatus: previewProviderStatus(),
          restartRequired: false,
          modelHotReloaded: true,
        };
      }
      if (command === "delete_route") {
        const routeId = String(args.routeId || "");
        const route = previewConfig.profiles.find((profile) => profile.id === routeId);
        if (!route) return { status: "failed", message: "找不到要删除的线路" };
        if (previewConfig.profiles.length <= 1) {
          return { status: "failed", message: "至少需要保留一条线路" };
        }
        const providerId = routeProviderId(route);
        const profiles = previewConfig.profiles.filter((profile) => profile.id !== routeId);
        delete previewConfig.selectedModelsByProvider[providerId];
        if (previewConfig.modelContextByProvider) delete previewConfig.modelContextByProvider[providerId];
        if (previewConfig.modelReasoningEffortsByProvider) delete previewConfig.modelReasoningEffortsByProvider[providerId];
        delete previewConfig.manualThirdPartyModelsByProvider[providerId];
        delete previewConfig.declaredOfficialModelsByProvider[providerId];
        delete previewConfig.upstreamModelsByProvider[providerId];
        previewConfig = {
          ...previewConfig,
          settingsRevision: previewConfig.settingsRevision + 1,
          profiles,
          activeProfileId:
            previewConfig.activeProfileId === routeId
              ? profiles[0].id
              : previewConfig.activeProfileId,
        };
        refreshPreviewModelState();
        return {
          status: "ok",
          config: previewConfig,
          modelState: previewModelState,
          providerStatus: previewProviderStatus(),
          restartRequired: false,
          modelHotReloaded: true,
        };
      }
      if (command === "fetch_route_models") {
        const routeId = String(args.routeId || "");
        const route = previewConfig.profiles.find((profile) => profile.id === routeId);
        if (!route) return { status: "failed", message: "找不到要同步模型的线路" };
        if (route.enabled === false) return { status: "failed", message: "线路已禁用，不能同步模型" };
        const providerId = routeProviderId(route);
        const fetchedModels = uniqueModelIds([
          ...previewUpstreamModels,
          ...(providerId === "backup" ? ["claude-sonnet-4-5"] : []),
        ]);
        const supportsAutoReview = includesModelId(
          fetchedModels,
          AUTO_REVIEW_MODEL,
        );
        const models = fetchedModels.filter(
          (model) => !modelIdsEqual(model, AUTO_REVIEW_MODEL),
        );
        previewConfig = {
          ...previewConfig,
          settingsRevision: previewConfig.settingsRevision + 1,
          profiles: previewConfig.profiles.map((profile) =>
            profile.id === routeId
              ? { ...profile, supportsAutoReview }
              : profile,
          ),
          upstreamModelsByProvider: {
            ...previewConfig.upstreamModelsByProvider,
            [providerId]: models,
          },
          modelReasoningEffortsByProvider: {
            ...previewConfig.modelReasoningEffortsByProvider,
            [providerId]: Object.fromEntries(
              Object.entries(previewConfig.modelReasoningEffortsByProvider?.[providerId] ?? {})
                .filter(([model]) => includesModelId(models, model)),
            ),
          },
        };
        refreshPreviewModelState();
        return {
          status: "ok",
          config: previewConfig,
          modelState: previewModelState,
          routeModelState: previewModelStateForProfile(route),
          providerStatus: previewProviderStatus(),
          models,
          restartRequired: false,
          modelHotReloaded: true,
        };
      }
      if (command === "save_selected_models") {
        const routeId = String(args.routeId || "");
        const targetProfile = previewConfig.profiles.find(
          (profile) => profile.id === routeId,
        ) || activePreviewProfile();
        const providerId = targetProfile ? routeProviderId(targetProfile) : "primary";
        const officialModels = (args.officialModels as string[]) || [];
        const thirdPartyModels = (args.thirdPartyModels as string[]) || [];
        const manualThirdPartyModels = (args.manualThirdPartyModels as string[]) || [];
        const supportsAutoReview =
          typeof args.supportsAutoReview === "boolean"
            ? args.supportsAutoReview
            : targetProfile?.supportsAutoReview === true;
        const supportedModels = uniqueModelIds([
          ...officialModels,
          ...thirdPartyModels,
        ]).filter((model) => !modelIdsEqual(model, AUTO_REVIEW_MODEL));
        const availableModels = targetProfile?.authMode === "officialAccount"
          ? previewOfficialModels.map((model) => model.slug)
          : uniqueModelIds([
              ...(previewConfig.upstreamModelsByProvider[providerId] || []),
              ...supportedModels,
            ]);
        previewConfig.modelContextByProvider = { ...previewConfig.modelContextByProvider,
          [providerId]: Object.fromEntries(Object.entries((args.modelContexts as Record<string, import("../App.types").ModelContextConfig> | undefined)
            ?? previewConfig.modelContextByProvider?.[providerId] ?? {}).filter(([model]) => includesModelId(availableModels, model))) };
        previewConfig.modelReasoningEffortsByProvider = { ...previewConfig.modelReasoningEffortsByProvider,
          [providerId]: Object.fromEntries(Object.entries((args.reasoningEfforts as Record<string, import("../App.types").ModelReasoningEffort[]> | undefined)
            ?? previewConfig.modelReasoningEffortsByProvider?.[providerId] ?? {}).filter(([model]) => includesModelId(availableModels, model))) };
        if (args.modelUltrafast !== undefined) {
          previewConfig.modelUltrafastByProvider = {
            ...previewConfig.modelUltrafastByProvider,
            [providerId]: args.modelUltrafast as Record<string, boolean>,
          };
        }
        previewConfig = {
          ...previewConfig,
          settingsRevision: previewConfig.settingsRevision + 1,
          profiles: previewConfig.localRouterEnabled ? previewConfig.profiles.map((profile) =>
            profile.id === targetProfile?.id
              ? { ...profile, supportsAutoReview }
              : profile,
          ) : previewConfig.profiles,
          selectedModelsByProvider: {
            ...previewConfig.selectedModelsByProvider,
            [providerId]: (targetProfile?.authMode === "officialAccount" ? officialModels : thirdPartyModels).filter(
              (model) => !modelIdsEqual(model, AUTO_REVIEW_MODEL),
            ),
          },
          manualThirdPartyModelsByProvider: {
            ...previewConfig.manualThirdPartyModelsByProvider,
            [providerId]: manualThirdPartyModels.filter(
              (model) => !modelIdsEqual(model, AUTO_REVIEW_MODEL),
            ),
          },
          declaredOfficialModelsByProvider: {
            ...previewConfig.declaredOfficialModelsByProvider,
            [providerId]: previewConfig.localRouterEnabled ? officialModels : [],
          },
          upstreamModelsByProvider: {
            ...previewConfig.upstreamModelsByProvider,
            [providerId]: previewConfig.localRouterEnabled ? supportedModels : uniqueModelIds([
              ...(previewConfig.upstreamModelsByProvider[providerId] || []),
              ...supportedModels,
            ]),
          },
        };
        refreshPreviewModelState();
        return {
          status: "ok",
          config: previewConfig,
          modelState: previewModelState,
          restartRequired: false,
          modelHotReloaded: true,
          customContextsRestored: false,
        };
      }
      if (command === "reorder_route_models") {
        const routeId = String(args.routeId || "");
        const targetProfile = previewConfig.profiles.find(
          (profile) => profile.id === routeId,
        );
        if (!targetProfile) {
          return { status: "failed", message: "找不到要调整模型顺序的线路" };
        }
        const providerId = routeProviderId(targetProfile);
        previewConfig = {
          ...previewConfig,
          settingsRevision: previewConfig.settingsRevision + 1,
          selectedModelsByProvider: {
            ...previewConfig.selectedModelsByProvider,
            [providerId]: uniqueModelIds((args.models as string[]) || []),
          },
        };
        refreshPreviewModelState();
        return {
          status: "ok",
          config: previewConfig,
          modelState: previewModelState,
          restartRequired: false,
          modelHotReloaded: true,
        };
      }
      if (command === "save_default_model") {
        const model = String(args.model || "");
        const routeId = String(args.routeId || "");
        const targetProfile = previewConfig.profiles.find(
          (profile) => profile.id === routeId,
        ) || activePreviewProfile();
        if (!targetProfile) {
          return { status: "failed", message: "找不到要设置默认模型的线路" };
        }
        previewConfig = {
          ...previewConfig,
          settingsRevision: previewConfig.settingsRevision + 1,
          activeProfileId: targetProfile.id,
          defaultModel: routeModelAlias(targetProfile, model),
        };
        if (targetProfile?.id === previewConfig.activeProfileId) {
          previewModelState = { ...previewModelState, defaultModel: model };
        }
        return {
          status: "ok",
          config: previewConfig,
          modelState: previewModelState,
          restartRequired: false,
          modelHotReloaded: true,
        };
      }
      if (command === "save_official_route_models") {
        const efforts = args.reasoningEfforts;
        if (efforts !== undefined && (!efforts || typeof efforts !== "object"
          || Array.isArray(efforts) || Object.keys(efforts).length > 0)) {
          return { status: "failed", message: "官方线路的思考强度由官方模型目录决定，请移除 reasoningEfforts 参数" };
        }
        const routeId = String(args.routeId || "").trim();
        const targetProfile = previewConfig.profiles.find((profile) => profile.id === routeId);
        if (targetProfile?.authMode !== "officialAccount") {
          return { status: "failed", message: "找不到要更新模型的官方账号线路" };
        }
        if (!Array.isArray(args.models) || args.models.some((id) => typeof id !== "string")) {
          return { status: "failed", message: "models 必须是模型 ID 字符串数组" };
        }
        const available = new Map(previewOfficialModels.map(({ slug }) => [modelKey(slug), slug]));
        const models = [];
        for (const id of uniqueModelIds(args.models)) {
          const slug = available.get(modelKey(id));
          if (!slug) return { status: "failed", message: `模型 ${id} 不在官方模型列表中` };
          models.push(slug);
        }
        if (!models.length) {
          return { status: "failed", message: "官方线路至少需要保留一个模型" };
        }
        const accountId = String(args.accountId ?? "").trim();
        if (accountId && targetProfile.officialAccountId !== accountId) {
          return { status: "failed", message: "官方账号与要保存的线路不匹配" };
        }
        if (!accountId && (args.routeName !== undefined || args.routeShortName !== undefined)) {
          return { status: "failed", message: "保存官方线路名称时必须提供 accountId" };
        }
        const account = previewOfficialAccounts.find((item) => item.id === targetProfile.officialAccountId)!;
        const draft = {
          routeName: String(args.routeName ?? account.routeName).trim(),
          routeShortName: String(accountId ? args.routeShortName ?? "" : account.routeShortName).trim(),
          baseUrl: String(args.baseUrl ?? account.baseUrl ?? "").trim(),
          upstreamProxy: String(args.upstreamProxy ?? account.upstreamProxy ?? "").trim(),
          maxConcurrency: String(args.maxConcurrency ?? account.maxConcurrency ?? 0),
        };
        const errors = validateOfficialRouteSettings(draft, previewConfig.profiles, previewOfficialAccounts, account.id);
        const error = Object.values(errors).find(Boolean);
        if (error) return { status: "failed", message: error };
        const providerId = routeProviderId(targetProfile);
        previewConfig.modelContextByProvider = { ...previewConfig.modelContextByProvider,
          [providerId]: Object.fromEntries(Object.entries((args.modelContexts as Record<string, import("../App.types").ModelContextConfig> | undefined)
            ?? previewConfig.modelContextByProvider?.[providerId] ?? {}).filter(([model]) => available.has(modelKey(model)))) };
        previewConfig = {
          ...previewConfig,
          settingsRevision: previewConfig.settingsRevision + 1,
          showAccountUsageInHeader: typeof args.showAccountUsageInHeader === "boolean"
            ? args.showAccountUsageInHeader
            : previewConfig.showAccountUsageInHeader,
          profiles: previewConfig.profiles.map((profile) =>
            profile.id === routeId
              ? {
                  ...profile,
                  ...(typeof args.enabled === "boolean" ? { enabled: args.enabled } : {}),
                }
              : profile
          ),
          selectedModelsByProvider: {
            ...previewConfig.selectedModelsByProvider,
            [providerId]: models,
          },
        };
        if (previewConfig.activeProfileId === routeId && args.enabled === false) {
          previewConfig.activeProfileId = previewConfig.profiles.find(
            (profile) => profile.enabled !== false,
          )?.id || routeId;
        }
        const defaultModel = models.find((candidate) =>
          modelIdsEqual(routeModelAlias(targetProfile, candidate), previewConfig.defaultModel),
        ) || models[0];
        if (!models.some((candidate) =>
          modelIdsEqual(routeModelAlias(targetProfile, candidate), previewConfig.defaultModel),
        )) {
          previewConfig = {
            ...previewConfig,
            defaultModel: routeModelAlias(targetProfile, defaultModel),
          };
        }
        if (targetProfile.id === previewConfig.activeProfileId) {
          const selected = new Set(models.map(modelKey));
          previewModelState = {
            ...previewModelState,
            officialModels: previewOfficialModels.map((model) => ({
              ...model,
              supported: selected.has(modelKey(model.slug)),
            })),
            defaultModel,
          };
        }
        account.routeName = draft.routeName;
        account.routeShortName = draft.routeShortName;
        account.baseUrl = draft.baseUrl || undefined;
        account.upstreamProxy = draft.upstreamProxy || undefined;
        account.maxConcurrency = Number(draft.maxConcurrency);
        previewDeriveOfficialProfiles();
        return {
          status: "ok",
          config: previewConfig,
          modelState: previewModelState,
          restartRequired: false,
          modelHotReloaded: true,
          customContextsRestored: false,
          ...(accountId
            ? {
                accounts: previewOfficialAccounts,
                defaultAccountId: previewDefaultOfficialAccountId(),
                officialAccountAvailable: true,
                accountId: account.id,
              }
            : {}),
        };
      }
      if (command === "restart_codey") {
        externalOlemChanged = false;
        previewLaunchId = `preview-${Date.now()}`;
        launchOlemEnabled = previewConfig.olemEnabled;
        launchOlemLocal = previewConfig.olemLocal ?? null;
        previewOlemStartupError = launchOlemEnabled && changedOlem && launchOlemLocal?.sha256 === exampleLocal.sha256
          ? changedOlemMessage
          : launchOlemEnabled && previewOlemStatus.userConfigured ? "Codex 已有外部 Olem 配置" : null;
        previewOlemActive = launchOlemEnabled && !previewOlemStartupError &&
          (Boolean(launchOlemLocal) || previewOlemStatus.available) && !previewOlemStatus.detectionFailed;
        previewLocalActive = previewOlemActive ? launchOlemLocal : null;
        previewOlemStatus.runningVersion = previewOlemActive && !previewLocalActive ? previewOlemStatus.version : undefined;
        return { status: "restarting" };
      }
      if (command === "repair_codex_config") {
        await new Promise((resolve) => setTimeout(resolve, 1800));
        if (configRepairPreview === "failure") throw new Error("预览：无法写入配置目录，已记录错误日志");
        previewConfigLoadFailed = false;
        return {
          message: configRepairPreview === "unchanged" ? "Codex 配置检查通过，无需修改" : "Codex 配置已修复",
          configPath: "/preview/.codex/config.toml",
          repaired: configRepairPreview !== "unchanged",
          backupPath: null,
        };
      }
      if (command === "get_device_machine_no") {
        return "m_preview_codey_device_001";
      }
      if (command === "check_for_updates") {
        return {
          currentVersion: "0.1.0",
          latestVersion: "0.2.0",
          updateAvailable: true,
          selectedAsset: {
            platform: "macos",
            arch: "arm64",
            packageType: "app-zip",
            fileName: "Codey-0.2.0-macos-arm64-unsigned.zip",
            url: "https://updates.example.com/releases/v0.2.0/Codey-0.2.0-macos-arm64-unsigned.zip",
            sha256:
              "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            size: 31_911_421,
          },
        };
      }
      if (command === "download_update") {
        return {
          latestVersion: "0.2.0",
          filePath: "/tmp/codey-updates/Codey-0.2.0-macos-arm64-unsigned.zip",
          fileName: "Codey-0.2.0-macos-arm64-unsigned.zip",
          size: 31_911_421,
          sha256:
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
          asset: {
            platform: "macos",
            arch: "arm64",
            packageType: "app-zip",
            fileName: "Codey-0.2.0-macos-arm64-unsigned.zip",
            url: "https://updates.example.com/releases/v0.2.0/Codey-0.2.0-macos-arm64-unsigned.zip",
            sha256:
              "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            size: 31_911_421,
          },
        };
      }
      if (command === "install_downloaded_update") {
        return { status: "installing" };
      }
      if (command === "test_notification_channel") {
        const channel = args.channel as {
          kind?: string;
          url?: string;
          botToken?: string;
          contextToken?: string;
          chatId?: string;
        } | undefined;
        const configured = channel?.kind === "telegram" || channel?.kind === "wechatClaw"
          ? Boolean(
            channel.botToken?.trim() &&
              channel.chatId?.trim() &&
              (channel.kind !== "wechatClaw" ||
                (channel.url?.trim() && channel.contextToken?.trim())),
          )
          : channel?.kind === "ntfy"
            ? Boolean(channel.url?.trim() && channel.chatId?.trim())
            : Boolean(channel?.url?.trim());
        return configured
          ? { status: "ok", eventId: "preview-notification-test" }
          : { status: "failed", message: "请先完成渠道配置" };
      }
      if (command === "start_wechat_claw_login") {
        return {
          loginId: "preview-wechat-claw-login",
          status: "wait",
          qrCode: "preview-wechat-claw-qr-code",
          qrCodeImageUrl: "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='192' height='192' viewBox='0 0 12 12'%3E%3Crect width='12' height='12' fill='white'/%3E%3Cpath d='M1 1h3v3H1zm7 0h3v3H8zM1 8h3v3H1zm4-4h2v2H5zm1 3h2v2H6zm3 2h2v2H9zM4 8h1v3H4zm5-3h2v1H9z' fill='%231d1d1f'/%3E%3C/svg%3E",
        };
      }
      if (command === "poll_wechat_claw_login") {
        return {
          status: "confirmed",
          baseUrl: "https://ilinkai.weixin.qq.com",
          botToken: "preview-wechat-claw-token",
          recipientId: "preview-user@im.wechat",
          contextToken: "preview-wechat-claw-context",
        };
      }
      if (command === "fetch_prompt_optimization_models") {
        return { models: previewModelState.upstreamModels };
      }
      if (command === "test_prompt_optimization") {
        return {
          status: "ok",
          result: { httpStatus: 200, responsePreview: "preview" },
        };
      }
      if (command === "cancel_storage_cleanup_scan") {
        const scanId = typeof args.scanId === "string" ? args.scanId : "";
        if (scanId) previewStorageCancelledScanIds.add(scanId);
        return { status: "ok" };
      }
      if (command === "scan_storage_cleanup") {
        const scanId =
          typeof args.scanId === "string" && args.scanId
            ? args.scanId
            : `mock-scan-${Date.now()}`;
        previewStorageScanStarts.set(scanId, Date.now());
        await new Promise((resolve) => setTimeout(resolve, PREVIEW_STORAGE_SCAN_MS));
        previewStorageScanStarts.delete(scanId);
        if (previewStorageCancelledScanIds.has(scanId)) {
          return { status: "cancelled", scanId };
        }
        const recommended = [
          previewStorageGroup(
            "database-space", "recommended", "databaseSpace", "Codex 数据库空闲空间",
            `Codex 数据目录（${PREVIEW_CODEX}）`,
            "数据库中已删除记录留下的空闲页，Codex 启用了增量回收但没有及时整理",
            "不删除任何记录，只缩小数据库文件；整理期间 Codex 的写入可能短暂等待",
          ),
          previewStorageGroup(
            "deleted-sessions", "recommended", "deletedSessionData", "已删除会话的残留数据",
            `Codex 数据目录（${PREVIEW_CODEX}）`,
            "会话 ID 已不在 Codex 会话表、桌面端会话列表、会话索引和任何会话正文中，无法再被打开",
            "不影响现有会话；已删除会话遗留的历史记录、模型记录和计划文件一并移除",
          ),
          previewStorageGroup(
            "codex-temp", "recommended", "codexTempFiles", "Codex 运行临时文件",
            `Codex 数据目录（${PREVIEW_CODEX}）`,
            "Codex 进程运行时创建的命令别名与临时 Git 克隆目录，所属进程已退出或超过一天未使用",
            "不影响 Codex 功能，需要时会重新创建",
          ),
          previewStorageGroup(
            "legacy-residues", "recommended", "legacyResidue", "旧版本遗留数据",
            "Codey 配置目录与 Codex 数据目录",
            "早期 Codey 版本创建、当前版本已不再读写的目录与文件，且最近 30 天没有任何写入",
            "不影响当前功能；其中的旧备份无法再通过当前版本恢复",
          ),
          !previewStorageCleanedIds.has("updates") && {
            id: "updates",
            group: "recommended",
            category: "updates",
            title: "旧更新安装包和中断下载",
            sourceLabel: "Codey 更新目录（~/Library/Application Support/com.Codey.Codey/updates）",
            basis: "已完成安装的下载副本（不高于当前 v0.1.9 且无待安装/回退引用）或已确认中断的 .download 暂存文件",
            impact: "保留已安装版本，再次使用该安装包需要重新下载",
            count: 2,
            countUnit: "个文件",
            sizeBytes: 34_812_928,
            showSize: true,
            selectable: true,
            defaultSelected: true,
            paths: [
              {
                path: "/Users/demo/Library/Application Support/com.Codey.Codey/updates/v0.1.8/Codey-0.1.8-macos-arm64.zip",
                sizeBytes: 31_457_280,
              },
              {
                path: "/Users/demo/Library/Application Support/com.Codey.Codey/updates/v0.1.9/.Codey-0.1.9-macos-arm64.zip.download",
                sizeBytes: 3_355_648,
              },
            ],
            pathsTruncatedCount: 0,
          },
          !previewStorageCleanedIds.has("patch-cache") && {
            id: "patch-cache",
            group: "recommended",
            category: "patchCache",
            title: "页面补丁缓存",
            sourceLabel: "页面补丁缓存目录（~/.codex-session-delete/renderer-patch-cache）",
            basis: "Codey 能识别、可按需重建的缓存条目，清理时与后台缓存读写协调",
            impact: "下次访问时重新生成，首次加载可能稍慢",
            count: 18,
            countUnit: "个缓存文件",
            sizeBytes: 12_582_912,
            showSize: true,
            selectable: true,
            defaultSelected: true,
            paths: [
              {
                path: "/Users/demo/.codex-session-delete/renderer-patch-cache/a1b2c3d4e5f60718-24191.589dcc9878.js",
                sizeBytes: 9_437_184,
              },
              {
                path: "/Users/demo/.codex-session-delete/renderer-patch-cache/a1b2c3d4e5f60718-asset-scan.json",
                sizeBytes: 3_145_728,
              },
            ],
            pathsTruncatedCount: 16,
          },
          !previewStorageCleanedIds.has("session-transfers") && {
            id: "session-transfers",
            group: "recommended",
            category: "sessionTransfers",
            title: "会话导入和导出暂存文件",
            sourceLabel: "会话传输目录（~/.codex/tmp/codey-session-transfers）",
            basis: "位于专用传输目录的已知 .part 文件，距最后修改至少 6 小时，且确认传输已结束",
            impact: "清掉残片，保留原始会话和用户已导出的文件",
            count: 1,
            countUnit: "个文件",
            sizeBytes: 4_194_304,
            showSize: true,
            selectable: true,
            defaultSelected: true,
            paths: [
              {
                path: "/Users/demo/.codex/tmp/codey-session-transfers/export-0192b8a0-1111-7000-8000-000000000001.part",
                sizeBytes: 4_194_304,
              },
            ],
            pathsTruncatedCount: 0,
          },
        ].filter((item): item is Exclude<typeof item, false> => Boolean(item));

        const backupChildren = [
          !previewStorageCleanedIds.has("startup-backup:1732700000000-4102") && {
            id: "startup-backup:1732700000000-4102",
            title: "启动配置备份 · 1732700000000-4102",
            path: "/Users/demo/Library/Application Support/com.Codey.Codey/codex-backups/1732700000000-4102",
            count: 3,
            countUnit: "个文件",
            sizeBytes: 24_576,
            createdAtMs: 1732700000000,
          },
          !previewStorageCleanedIds.has("startup-backup:1732600000000-3980") && {
            id: "startup-backup:1732600000000-3980",
            title: "启动配置备份 · 1732600000000-3980",
            path: "/Users/demo/Library/Application Support/com.Codey.Codey/codex-backups/1732600000000-3980",
            count: 2,
            countUnit: "个文件",
            sizeBytes: 16_384,
            createdAtMs: 1732600000000,
          },
        ].filter((item): item is Exclude<typeof item, false> => Boolean(item));

        const manual = [
          previewStorageGroup(
            "rotated-logs", "manual", "rotatedLogs", "诊断日志历史副本",
            "Codey 状态目录与子代理状态目录",
            "日志写满后轮转出的旧副本，当前正在写入的日志不在其中",
            "失去较早的排障记录，当前日志继续正常写入",
          ),
          previewStorageGroup(
            "codex-caches", "manual", "codexCache", "Codex 远端目录缓存",
            `Codex 数据目录（${PREVIEW_CODEX}）`,
            "Codex 从远端获取的应用与插件目录缓存",
            "支持在线清理；正被读写或占用的缓存会自动保留，其余内容在 Codex 下次使用时重新下载或生成",
          ),
          previewStorageGroup(
            "codex-app-cache", "manual", "codexAppCache", "Codex 应用缓存与旧日志",
            `Codex 应用数据目录（${PREVIEW_APP}）`,
            "Codex 桌面应用的渲染缓存、组件下载缓存、已处理的崩溃报告和 7 天前的日志",
            "支持在线清理；正被 Codex 占用的文件会自动保留，已清理的缓存和产物运行环境按需重建，下次启动或预览可能稍慢",
          ),
          !previewStorageCleanedIds.has("request-logs") &&
            previewRouteRequestLogs.length > 0 && {
              id: "request-logs",
              group: "manual",
              category: "requestLogs",
              title: "全部本地请求日志",
              sourceLabel: "Codey 状态目录（~/.codex-session-delete）",
              basis: "作为一个整体清理；沿用现有流程停止日志写入，清理完成后按原设置恢复采集",
              impact: "请求明细及依赖它们的历史用量、速度和错误统计一并清空",
              count: 2,
              countUnit: "个日志文件",
              sizeBytes: 8_388_608,
              showSize: true,
              selectable: true,
              defaultSelected: false,
              paths: [
                {
                  path: "/Users/demo/.codex-session-delete/route-requests.sqlite3",
                  sizeBytes: 6_291_456,
                },
                {
                  path: "/Users/demo/.codex-session-delete/route-requests.ndjson",
                  sizeBytes: 2_097_152,
                },
              ],
              pathsTruncatedCount: 0,
            },
          !previewStorageCleanedIds.has("plugin-logs:ppt-bridge") && {
            id: "plugin-logs:ppt-bridge",
            group: "manual",
            category: "pluginLogs",
            title: "插件诊断日志 · PPT Bridge",
            sourceLabel: "插件 PPT Bridge 日志目录（~/.codex-session-delete/codey-plugins/installed/ppt-bridge/logs）",
            basis: "取得该插件日志写入锁后，清空当前及上一份轮转日志",
            impact: "失去该插件的历史排障记录，保留插件、配置和数据",
            count: 2,
            countUnit: "个日志文件",
            sizeBytes: 524_288,
            showSize: true,
            selectable: true,
            defaultSelected: false,
            paths: [
              {
                path: "/Users/demo/.codex-session-delete/codey-plugins/installed/ppt-bridge/logs/plugin.log",
                sizeBytes: 393_216,
              },
              {
                path: "/Users/demo/.codex-session-delete/codey-plugins/installed/ppt-bridge/logs/host.log",
                sizeBytes: 131_072,
              },
            ],
            pathsTruncatedCount: 0,
          },
          backupChildren.length > 0 && {
            id: "startup-backups",
            group: "manual",
            category: "startupBackups",
            title: "旧启动配置备份",
            sourceLabel: "Codey 启动备份目录（~/Library/Application Support/com.Codey.Codey/codex-backups）",
            basis: "超出最近五份启动备份保留数量，且没有恢复流程引用（Codey 自身的三份滚动配置备份保留原策略）",
            impact: "失去从所选旧副本恢复启动配置的能力",
            count: backupChildren.length,
            countUnit: "份备份",
            sizeBytes: backupChildren.reduce((sum, c) => sum + c.sizeBytes, 0),
            showSize: true,
            selectable: true,
            defaultSelected: false,
            paths: backupChildren.map((c) => ({
              path: c.path,
              sizeBytes: c.sizeBytes,
            })),
            pathsTruncatedCount: 0,
            children: backupChildren,
          },
        ].filter((item): item is Exclude<typeof item, false> => Boolean(item));

        const protectedItems = [
          {
            id: "protected:updates",
            group: "protected",
            category: "protectedResource",
            overridable: true,
            overridableBytes: 31_911_421,
            title: "受保护的更新文件或待安装包",
            sourceLabel: "Codey 更新目录（~/Library/Application Support/com.Codey.Codey/updates）",
            basis: "高于当前版本 v0.1.9，属于待安装的新版本更新包",
            impact: "待安装或更新版本的安装包；确认后可手动删除，需要时重新下载，正在下载或安装的部分不会删除",
            count: 1,
            countUnit: "项",
            sizeBytes: 31_911_421,
            showSize: true,
            selectable: false,
            defaultSelected: false,
            paths: [
              {
                path: "/Users/demo/Library/Application Support/com.Codey.Codey/updates/v0.2.0/Codey-0.2.0-macos-arm64-unsigned.zip",
                sizeBytes: 31_911_421,
                note: "新版本待安装",
              },
            ],
            pathsTruncatedCount: 0,
          },
          {
            id: "protected:orphan-session:0",
            group: "protected",
            category: "orphanSessionRollout",
            overridable: true,
            overridableBytes: 184_320,
            title: "未登记的会话 · 帮我整理一下本周的发布日志",
            sourceLabel: "Codex 普通会话目录",
            basis: "会话正文文件里的会话 ID（包括文件名中的所属会话）既不在 Codex 会话表中，也不在会话索引中，Codex 会话列表里看不到它；属于现存会话的历史分段已排除",
            impact: "常见于导入中断、索引损坏或其他工具写入；这可能是该会话唯一的副本，确认不需要后再手动删除",
            count: 1,
            countUnit: "个会话文件",
            sizeBytes: 184_320,
            showSize: true,
            selectable: false,
            defaultSelected: false,
            paths: [
              {
                path: "/Users/demo/.codex/sessions/2026/12/01/rollout-2026-12-01-01930000-0000-7000-8000-000000000888.jsonl",
                sizeBytes: 184_320,
                note: "所属项目：/Users/demo/Desktop/my-app",
              },
            ],
            pathsTruncatedCount: 0,
            sessionMeta: {
              sessionId: "01930000-0000-7000-8000-000000000888",
              project: "/Users/demo/Desktop/my-app",
              lastActiveMs: Date.now() - 3600_000 * 14,
              filePath:
                "/Users/demo/.codex/sessions/2026/12/01/rollout-2026-12-01-01930000-0000-7000-8000-000000000888.jsonl",
              archived: false,
              preview: "帮我整理一下本周的发布日志",
            },
          },
          {
            id: "protected:missing-rollout-index",
            group: "protected",
            category: "missingRolloutIndex",
            title: "会话索引与正文记录不一致",
            sourceLabel: "会话索引（~/.codex/session_index.jsonl）",
            basis: "索引中有条目但找不到对应会话正文，交由现有的启动维护流程核对",
            impact: "按条目数提示，不折算成可释放空间，也不在此页面直接改写索引",
            count: 2,
            countUnit: "条索引",
            sizeBytes: 0,
            showSize: false,
            selectable: false,
            defaultSelected: false,
            paths: [
              {
                path: "/Users/demo/.codex/session_index.jsonl",
                sizeBytes: 0,
                note: "2 条索引缺少磁盘会话正文",
              },
            ],
            pathsTruncatedCount: 0,
          },
        ];

        const recommendedTotalBytes = recommended.reduce((s, i) => s + i.sizeBytes, 0);
        const manualTotalBytes = manual.reduce((s, i) => s + i.sizeBytes, 0);
        const cleanablePaths = [...recommended, ...manual].flatMap((item) => item.paths);
        return {
          status: "ok",
          scanId,
          scannedAtMs: Date.now(),
          codexHome: "/Users/demo/.codex",
          recommended,
          manual,
          protected: protectedItems.filter((item) => !previewStorageCleanedIds.has(item.id)),
          unscannedScopes: [],
          overview: previewStorageOverview(cleanablePaths),
          recommendedTotalBytes,
          cleanableTotalBytes: recommendedTotalBytes + manualTotalBytes,
          protectedTotalBytes: protectedItems.reduce((s, i) => s + (i.showSize ? i.sizeBytes : 0), 0),
        };
      }
      if (command === "get_storage_cleanup_scan_progress") {
        const scanId = typeof args.scanId === "string" ? args.scanId : "";
        const startedAt = previewStorageScanStarts.get(scanId);
        if (startedAt === undefined) return { status: "idle", scanId };
        const total = PREVIEW_STORAGE_STAGES.length;
        const completed = Math.min(total - 1, Math.floor(((Date.now() - startedAt) / PREVIEW_STORAGE_SCAN_MS) * total));
        return {
          status: "running",
          scanId,
          total,
          completed,
          running: [PREVIEW_STORAGE_STAGES[completed], "空间占用统计"].filter((v, i, a) => a.indexOf(v) === i),
        };
      }
      if (command === "execute_storage_cleanup") {
        if (args.confirmed !== true) {
          return { status: "failed", message: "永久删除操作必须经过明确确认" };
        }
        const scanId = typeof args.scanId === "string" ? args.scanId : "mock-scan";
        const selectedItemIds = Array.isArray(args.selectedItemIds)
          ? (args.selectedItemIds as string[])
          : [];
        const sizeLookup: Record<string, { title: string; category: string; bytes: number; path: string }> = {
          updates: {
            title: "旧更新安装包和中断下载",
            category: "updates",
            bytes: 34_812_928,
            path: "/Users/demo/Library/Application Support/com.Codey.Codey/updates/v0.1.8",
          },
          "patch-cache": {
            title: "页面补丁缓存",
            category: "patchCache",
            bytes: 12_582_912,
            path: "/Users/demo/.codex-session-delete/renderer-patch-cache",
          },
          "session-transfers": {
            title: "会话导入和导出暂存文件",
            category: "sessionTransfers",
            bytes: 4_194_304,
            path: "/Users/demo/.codex/tmp/codey-session-transfers",
          },
          "request-logs": {
            title: "全部本地请求日志",
            category: "requestLogs",
            bytes: 8_388_608,
            path: "/Users/demo/.codex-session-delete/route-requests.sqlite3",
          },
          "plugin-logs:ppt-bridge": {
            title: "插件诊断日志 · PPT Bridge",
            category: "pluginLogs",
            bytes: 524_288,
            path: "/Users/demo/.codex-session-delete/codey-plugins/installed/ppt-bridge/logs",
          },
          "startup-backup:1732700000000-4102": {
            title: "旧启动配置备份（1732700000000-4102）",
            category: "startupBackups",
            bytes: 24_576,
            path: "/Users/demo/Library/Application Support/com.Codey.Codey/codex-backups/1732700000000-4102",
          },
          "startup-backup:1732600000000-3980": {
            title: "旧启动配置备份（1732600000000-3980）",
            category: "startupBackups",
            bytes: 16_384,
            path: "/Users/demo/Library/Application Support/com.Codey.Codey/codex-backups/1732600000000-3980",
          },
        };
        if (args.confirmedProtected === true) {
          sizeLookup["protected:updates"] = {
            title: "受保护的更新文件或待安装包",
            category: "protectedResource",
            bytes: 31_911_421,
            path: "/Users/demo/Library/Application Support/com.Codey.Codey/updates/v0.2.0",
          };
          sizeLookup["protected:orphan-session:0"] = {
            title: "待核对会话正文 · 01930000-0000-7000-8000-000000000888",
            category: "orphanSessionRollout",
            bytes: 184_320,
            path: "/Users/demo/.codex/sessions/2026/12/01",
          };
        }
        for (const [childId, child] of Object.entries(previewStorageChildren)) {
          const [parentId] = childId.split(":");
          sizeLookup[childId] = {
            title: `${({
              "legacy-residues": "旧版本遗留数据",
              "rotated-logs": "诊断日志历史副本",
              "codex-caches": "Codex 远端目录缓存",
              "deleted-sessions": "已删除会话的残留数据",
              "database-space": "Codex 数据库空闲空间",
              "codex-temp": "Codex 运行临时文件",
              "codex-app-cache": "Codex 应用缓存与旧日志",
            } as Record<string, string>)[parentId] ?? parentId} · ${child.title}`,
            category: parentId,
            bytes: child.sizeBytes,
            path: child.path,
          };
        }
        const cleaned = [];
        const skipped = [];
        let actualFreedBytes = 0;
        for (const id of selectedItemIds) {
          if (id === "legacy-residues:session-backups") {
            skipped.push({
              id: `${id}:skipped`,
              category: "legacyResidue",
              title: "旧版本遗留数据 · 旧版会话删除备份",
              freedBytes: 0,
              affectedCount: 1,
              paths: [previewStorageChildren[id].path],
              reason: "扫描后有文件发生变化或新增，这部分已保留",
            });
          }
          const info = sizeLookup[id];
          if (!info) continue;
          previewStorageCleanedIds.add(id);
          if (id === "request-logs") {
            previewRouteRequestLogs.length = 0;
          }
          actualFreedBytes += info.bytes;
          cleaned.push({
            id,
            category: info.category,
            title: info.title,
            freedBytes: info.bytes,
            affectedCount: 1,
            paths: [info.path],
          });
        }
        return {
          status: "ok",
          scanId,
          actualFreedBytes,
          cleaned,
          skipped,
          failed: [],
        };
      }
      if (command === "reveal_storage_cleanup_path") {
        return { status: "ok" };
      }
      return { status: "ok" };
    };
  }
}

export {};
