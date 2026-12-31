import type { NotificationChannel } from "./notifications/types";

export type UpstreamProtocol =
  | "official"
  | "openaiResponses"
  | "openaiChatCompletions"
  | "anthropicMessages";

export type TransportOptions = {
  accountEmail: string;
  models?: Record<string, { contextWindow: number; autoCompactTokenLimit: number }>;
  imageGeneration?: boolean;
  imageEdit?: boolean;
};

export type PluginRouteSpec = {
  name: string;
  baseUrl: string;
  upstreamProtocol: string;
  models: string[];
  modelReasoningEfforts?: Record<string, string[]>;
  headers: Record<string, string>;
  shortName: string;
  transport?: TransportOptions;
};

export type Profile = {
  enabled?: boolean;
  id: string;
  name: string;
  shortName: string;
  baseUrl: string;
  apiKey: string;
  upstreamProtocol: UpstreamProtocol;
  authMode: "officialAccount" | "apiKey";
  apiKeyConfigured: boolean;
  clearApiKey?: boolean;
  modelRequestHeaders?: Record<string, string>;
  upstreamProxy?: string;
  /** 官方账号线路的最高并发数；0 或缺省表示不限制。 */
  maxConcurrency?: number;
  sourceProviderId?: string;
  pluginOwnerId?: string;
  /** 宿主已返回的插件声明；这里只使用独立于用户设置的模型能力。 */
  pluginRouteSpec?: PluginRouteSpec;
  officialAccount: boolean;
  /** 该线路是否启用了官方直连（SIWC）。 */
  officialSiwc?: boolean;
  /** 该线路来自哪个已保存的官方账号；多条官方线路靠它区分。 */
  officialAccountId?: string;
  supportsRemoteCompaction?: boolean;
  remoteCompactionProtocol?: "responses" | "compactEndpoint";
  supportsWebsockets?: boolean;
  supportsNativeWebSearch?: boolean;
  supportsAutoReview?: boolean;
};

export type PromptOptimizationConfig = {
  enabled: boolean;
  mode: "codeyRoute" | "manual";
  baseUrl: string;
  apiKey: string;
  apiKeyConfigured: boolean;
  clearApiKey?: boolean;
  model: string;
  upstreamProtocol:
    | "openaiResponses"
    | "openaiChatCompletions"
    | "anthropicMessages";
  instruction: string;
};

export type SubagentRoleId =
  | "codey_explorer"
  | "codey_worker"
  | "codey_reviewer"
  | "default";

export type SubagentRoleConfig = {
  enabled: boolean;
  model: string;
  reasoningEffort: string;
};

export type RouteRequestLogConfig = {
  enabled: boolean;
  backend: "ndjson" | "sqlite";
  queueCapacity: number;
  batchSize: number;
  flushIntervalMs: number;
  shutdownFlushTimeoutMs: number;
  sampleRatePerMillion: number;
  maxFileBytes: number;
  retainedFiles: number;
  retentionDays: number;
};

export type ModelContextConfig = {
  contextWindowTokens: number;
  autoCompactTokenLimit?: number | null;
  reserveOutputTokens?: number | null;
};

export type ModelReasoningEffort = {
  level: string;
  value: string;
};

export type Config = {
  settingsRevision: number;
  codeyUpdatePolicy: "off" | "stable" | "experimental";
  localRouterEnabled: boolean;
  routeRequestLog: RouteRequestLogConfig;
  streamMaxRetries: number;
  /** 流式响应触发会话重试的 HTTP 状态码；仅本地路由模式使用。 */
  streamRetryStatusCodes: number[];
  activeProfileId: string;
  profiles: Profile[];
  initialRouteImportCompleted: boolean;
  webhook: { channels: NotificationChannel[] };
  promptOptimization: PromptOptimizationConfig;
  codexAppPath: string;
  userScripts: string[];
  selectedModelsByProvider: Record<string, string[]>;
  modelContextByProvider?: Record<string, Record<string, ModelContextConfig>>;
  modelReasoningEffortsByProvider?: Record<
    string,
    Record<string, ModelReasoningEffort[]>
  >;
  modelUltrafastByProvider?: Record<string, Record<string, boolean>>;
  manualThirdPartyModelsByProvider: Record<string, string[]>;
  declaredOfficialModelsByProvider: Record<string, string[]>;
  upstreamModelsByProvider: Record<string, string[]>;
  upstreamSpeedTiersByProvider?: Record<string, Record<string, {
    service_tiers?: { id: string }[];
    additional_speed_tiers?: string[];
    default_service_tier?: string;
  }>>;
  modelAliasHistory?: Record<string, string>;
  defaultModel: string;
  slimCodexPet: boolean;
  gpuLaunchMode: "off" | "disableGpu" | "disableGpuRasterization";
  codexLaunchProxy: string;
  /** 留空时使用 Codey 管理的 Olem。 */
  olemLocal?: LocalOlem | null;
  olemEnabled: boolean;
  subagentOptimization: boolean;
  scopeGuard: boolean;
  subagentModel: string;
  subagentReasoningEffort: string;
  subagentRoles: Record<SubagentRoleId, SubagentRoleConfig>;
  miscModel: string;
  hideFullAccessWarning: boolean;
  showAccountUsageInHeader: boolean;
};

export type OfficialModelState = {
  slug: string;
  displayName: string;
  supported: boolean;
  supportedReasoningEfforts: string[];
  defaultReasoningEffort: string;
};

export type ThirdPartyModelState = {
  slug: string;
  supportedReasoningEfforts: string[];
  autoSupportedReasoningEfforts: string[];
  reasoningEfforts: ModelReasoningEffort[];
  defaultReasoningEffort: string;
};

export type ModelState = {
  officialModels: OfficialModelState[];
  officialModelIds: string[];
  thirdPartyModels: string[];
  thirdPartyModelMetadata?: ThirdPartyModelState[];
  manualThirdPartyModels: string[];
  upstreamModels: string[];
  syncedUltrafastModels?: string[];
  defaultModel: string;
};

export type LocalOlem = { path: string; version: string; sha256: string };
export type LocalOlemVersion = {
  version: string;
  compatible: boolean;
  source: "binary" | "package" | "checked" | "verified";
};
export type LocalOlemDiscovery = {
  paths: string[];
  versions: Record<string, LocalOlemVersion>;
  minimum: string;
  before: string;
  selected: LocalOlem | null;
  selectedError: string | null;
};

export type OlemStatus = {
  userConfigured: boolean;
  externalServerEnabled: boolean;
  externalOlem?: boolean;
  externalHooks?: boolean;
  detectionFailed: boolean;
  serverId?: string;
  projectName?: string;
  /** Codey 独立管理的版本是否可用。 */
  available: boolean;
  version?: string;
  unsupported?: boolean;
  /** 当前运行的 Codex 实例实际加载的版本。 */
  runningVersion?: string;
  /** 有可更新版本时返回。 */
  latestVersion?: string;
  installing?: boolean;
  checking?: boolean;
  downloadedBytes?: number;
  totalBytes?: number;
  installError?: string;
};

export type OlemUnmanageResult = {
  configFiles: string[];
  hooksFiles: string[];
  restartRequired: boolean;
  status: OlemStatus;
};

export type Maintenance = {
  sessionStatus?: string;
  sessionFilesFixed?: number;
  sqliteRowsUpdated?: number;
  ghostTasksPruned?: number;
  performanceStatus?: string;
  performanceDetail?: string;
  startupInjectionMode?: string;
};

export type InjectionScriptStatus = {
  id: string;
  name: string;
  source: "builtin" | "user";
  visibility: "feature" | "internal";
  status: "effective" | "executed" | "inactive" | "failed" | "unknown";
  detail?: string;
  error?: string;
};

export type OfficialAccount = {
  id: string;
  email?: string;
  planType?: string;
  accountId?: string;
  addedAt: number;
  lastRefresh?: string;
  routeName?: string;
  routeShortName?: string;
  maxConcurrency?: number;
  upstreamProxy?: string;
  /** 自定义 OpenAI 网关。留空时使用官方默认地址。 */
  baseUrl?: string;
  invalid?: boolean;
  invalidReason?: string;
  /** 官方直连（SIWC）凭据状态：none 未启用 / active 可用 / invalid 已失效。 */
  siwcStatus?: "none" | "active" | "invalid";
  siwcInvalidReason?: string;
  isDefault: boolean;
};

export type OfficialAccountsResult = {
  configApply?: ConfigApplyStatus | null;
  accounts?: OfficialAccount[];
  accountId?: string;
  defaultAccountId?: string | null;
  officialAccountAvailable?: boolean;
  officialAccountStatus?: string;
  config?: Config;
  modelState?: ModelState;
  restartRequired?: boolean;
  modelHotReloaded?: boolean;
  warning?: string;
};

export type ConfigApplyStatus = {
  revision: number;
  state: "pending" | "applied" | "restart_required" | "failed" | "saved";
  error?: string | null;
};

export type RuntimeStatus = {
  configApply?: ConfigApplyStatus | null;
  running: boolean;
  remoteCompaction?: {
    configured: boolean;
    active: boolean | null;
    configuredMode?: "local" | "remote" | "mixed";
    activeMode?: "local" | "remote" | "mixed" | null;
    restartRequired: boolean;
    blockingRoutes: Array<{ routeId: string; routeName: string; reason: string }>;
  };
  appVersion?: string;
  codeyLaunchId?: string;
  availableUpdate?: UpdateCheck;
  codexAppVersion?: string;
  clientPlatform?: string;
  restartRequired?: boolean;
  restartInProgress?: boolean;
  activeProfileId?: string;
  activeProfileName?: string;
  officialAccountAvailable?: boolean;
  startupError?: string;
  codexAppPath?: string;
  maintenance?: Maintenance;
  injectionScripts?: InjectionScriptStatus[];
  /** 本次启动实际注册的工具与本地来源。 */
  olemActive?: boolean;
  olemStartupError?: string | null;
  olemLocalActive?: LocalOlem | null;
  subagentOptimizationActive?: boolean;
  notificationChannelsActive?: boolean;
  activeNotificationChannelCount?: number;
};

export type PluginMarketplaceStatus = {
  status: "ready" | "needs_repair" | "error";
  needsRepair?: boolean;
  officialMarketplace?: boolean;
  officialPath?: string | null;
  remoteMarketplace?: boolean;
  remoteRegistered?: boolean;
  remotePath?: string | null;
  managedConfigCompatible?: boolean;
  localMarketplacePath?: string;
  initializedRemote?: boolean;
  configuredRemote?: boolean;
  configChanged?: boolean;
  message?: string;
};

export type ProviderStatus = {
  changed: boolean;
  provider: {
    id: string;
    name: string;
    official: boolean;
    baseUrl: string;
  };
};

export type Notice = { tone: "info" | "success" | "error"; text: string };
export type InlineResult = {
  tone: "idle" | "pending" | "success" | "error";
  text: string;
};

export type Confirmation = {
  action:
    | "restart"
    | "repair-codex-config"
    | "install-update"
    | "download-update"
    | "enable-experimental-updates"
    | "discard-settings-changes"
    | "delete-notification-channel"
    | "delete-route"
    | "delete-official-account"
    | "disable-official-account-siwc"
    | "set-default-official-account"
    | "remove-olem"
    | "unmanage-olem";
  title: string;
  description: string;
  releaseNotes?: string;
  confirmLabel: string;
  run: () => void;
  /// 用户点"稍后"/关闭对话框时触发，用于记录"本次不再提示"。
  onDismiss?: () => void;
};

export type RollbackDirective = { id: string; sourceVersion: string; targetVersion: string; reason: string };

export type UpdateCheck = {
  currentVersion: string;
  latestVersion: string;
  updateAvailable: boolean;
  selectedAsset?: UpdateAsset;
  releaseNotes?: string | null;
  publishId?: string | null;
  policyId?: string | null;
  rollback?: RollbackDirective | null;
};

export type UpdateAsset = {
  platform: string;
  arch: string;
  packageType: string;
  fileName: string;
  url: string;
  sha256: string;
  size: number;
};

export type UpdateDownload = {
  latestVersion: string;
  filePath: string;
  fileName: string;
  size: number;
  sha256: string;
  asset: UpdateAsset;
  publishId?: string | null;
  policyId?: string | null;
  rollback?: RollbackDirective | null;
};

/// 上一次更新安装留给本次启动的结果。助手在退出前写下，控制台读取后删除，
/// 保证同一次结果只提示一次。
export type UpdateInstallReport = {
  version: string;
  status: "started" | "installed" | "unverified" | "failed";
  message: string;
  writtenAt: number;
};

export type AppProps = {
  embedded?: boolean;
  modalContainer?: HTMLElement | null;
  modalVisible?: boolean;
  onAfterClose?: () => void;
  onClose?: () => void;
};
