import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import {
  IconBrandGithub,
  IconCheck,
  IconCircleArrowUp,
  IconDeviceFloppy as Save,
  IconGitBranch as GitBranch,
  IconLayoutDashboard,
  IconLoader2 as LoaderCircle,
  IconMessageCircleQuestion,
  IconRefresh as RefreshCw,
  IconSettings,
  IconX,
} from "@tabler/icons-react";
import { invoke } from "./api";
import { rememberOfficialAccounts } from "./officialAccountsRequests";
import { useDraftConfig } from "./useDraftConfig";
import { ModelPickerDialog } from "./AppDialogs";
import { SystemSettingsDialog } from "./SystemSettingsDialog";
import { FeaturePolicyCard, SubagentPolicyCard } from "./FeaturePolicyCard";
import { ModelSection } from "./ModelSection";
import { UsageAnalysisHeader, UsageAnalysisPanel } from "./UsageAnalysisPanel";
import { OperationsPanel } from "./OperationsPanel";
import { CodeyPluginsSection } from "./CodeyPluginsSection";
import { CodexExtensionsPage, type ExtensionTransport } from "./features/codex-extensions";
import { StorageCleanupPage } from "./features/storage-cleanup";
import {
  getNotificationChannelDefinition,
} from "./notifications";
import type { NotificationChannel } from "./notifications";
import { errorText, withTimeout } from "./appUtils";
import { includesModelId, modelSetting, uniqueModelIds } from "./modelIds";
import { enabledModelsForRoute, globalDefaultForRoute, routeProviderId, savedOfficialModelState } from "./modelRoutes";
import { prefixedRouteName } from "./routeShortNames";
import { customContextRestoredNote, subagentUpdateNote, type ModelRuntimeUpdate } from "./modelSelectionNotice";
import { PromptOptimizationCard } from "./PromptOptimizationCard";
import { PinnedAnnouncementBanner } from "./PinnedAnnouncementBanner";
import { pinnedAnnouncementFor } from "./pinnedAnnouncement";
import { CodeyBrandMark, SettingsModalShell, ToastContainerReadyContext } from "./SettingsModalShell";
import { SettingsPageHeader } from "./SettingsPageHeader";
import { SettingsLayout, type SettingsPageId } from "./SettingsLayout";
import { useModelSelection } from "./useModelSelection";
import { useRuntimeStatus } from "./useRuntimeStatus";
import { configApplyNotice } from "./configApply";
import { applyConfigCommandResult, type ConfigCommandResult } from "./configCommandResult";
import { useAppUpdates } from "./useAppUpdates";
import {
  ConfigApplyErrorToast,
  NoticeLoadingText,
  NoticeToast,
  useAppNoticeController,
} from "./useAppNotice";
import {
  ConfirmationDialogHost,
  useConfirmationController,
} from "./useConfirmationDialog";
import { useStableEvent } from "./useStableEvent";
import type {
  AppProps,
  ProviderStatus,
  Config,
  LocalOlem,
  OlemStatus,
  OlemUnmanageResult,
  ModelState,
  PluginMarketplaceStatus,
  Notice,
  Profile,
} from "./App.types";
import { Button, Tooltip } from "./components/ui";

const extensionRequest: ExtensionTransport = request => invoke("codex_extensions", { request });
const X = IconX;
const FEEDBACK_GROUP_QR_BASE_URL =
  "https://pub-2d17a6a8bc22426a92e297a59f55ccc3.r2.dev/qr.png";
const UNKNOWN_OLEM_STATUS: OlemStatus = {
  userConfigured: false,
  externalServerEnabled: false,
  detectionFailed: true,
  available: false,
};
const CONFIG_LOAD_TIMEOUT_MS = 30_000;
const PLUGIN_MARKETPLACE_STATUS_TIMEOUT_MS = 15_000;

function localDateCacheKey(date: Date) {
  return [
    date.getFullYear(),
    String(date.getMonth() + 1).padStart(2, "0"),
    String(date.getDate()).padStart(2, "0"),
  ].join("");
}

function thirdPartyRouteModelState(
  config: Config,
  route: Profile,
  catalog: ModelState,
): ModelState {
  const providerId = routeProviderId(route);
  const selectedModels = enabledModelsForRoute(config, route, []);
  return {
    officialModels: [],
    officialModelIds: [],
    thirdPartyModels: selectedModels,
    thirdPartyModelMetadata: catalog.thirdPartyModelMetadata,
    manualThirdPartyModels:
      modelSetting(config.manualThirdPartyModelsByProvider, providerId) ?? [],
    upstreamModels: uniqueModelIds([
      ...(modelSetting(config.upstreamModelsByProvider, providerId) ?? []),
      ...selectedModels,
    ]),
    defaultModel:
      globalDefaultForRoute(config, route, selectedModels) || selectedModels[0] || "",
  };
}

function ConfigApplyErrorToastHost(props: {
  active: boolean;
  configApply?: import("./App.types").ConfigApplyStatus | null;
  configApplyError?: string | null;
  onRetry: () => void;
}) {
  const ready = useContext(ToastContainerReadyContext);
  return <ConfigApplyErrorToast {...props} ready={ready} />;
}

export function App({
  embedded = false,
  modalContainer,
  modalVisible = true,
  onAfterClose,
  onClose,
}: AppProps) {
  const feedbackGroupQrUrl =
    `${FEEDBACK_GROUP_QR_BASE_URL}?date=${localDateCacheKey(new Date())}`;
  const {
    config,
    dirty,
    setDirty,
    retryStatusCodesDraft,
    changeRetryStatusCodesDraft,
    persistedConfigRef,
    setPersistedConfig,
    canSyncCurrentProvider,
    editConfig,
    updateDraft,
    isOnlyNativeRouterToggle,
    adoptRouteConfig,
    adoptSavedConfig,
    discardDraft,
  } = useDraftConfig();
  const overlayActive = !embedded || modalVisible;
  const activeRef = useRef(overlayActive);
  activeRef.current = overlayActive;
  const { status, setStatus, markRestartInProgress, refreshStatus, refreshStatusForLoad,
    restartStatusError, setRestartStatusError, acceptConfigApply, configApplyError, retryConfigApply } =
    useRuntimeStatus({
      active: overlayActive,
      embedded,
    });
  const [pluginMarketplaceStatus, setPluginMarketplaceStatus] =
    useState<PluginMarketplaceStatus | null>(null);
  const [providerStatus, setProviderStatus] = useState<ProviderStatus | null>(
    null,
  );
  const [olemStatus, setOlemStatus] =
    useState<OlemStatus>(UNKNOWN_OLEM_STATUS);
  const olemOperationRef = useRef(false);
  const olemDraftGeneration = useRef(0);
  useEffect(() => {
    if (!overlayActive) olemDraftGeneration.current += 1;
  }, [overlayActive]);
  const [usageAnalysisOpen, setUsageAnalysisOpen] = useState(false);
  const loadGenerationRef = useRef(0);
  const settingsScroll = useRef<HTMLDivElement>(null);
  const usageReturn = useRef<{ trigger: HTMLElement; scrollTop: number } | null>(null);
  const handleOpenUsageAnalysis = useCallback((trigger: HTMLElement) => {
    usageReturn.current = { trigger, scrollTop: settingsScroll.current?.scrollTop ?? 0 };
    setUsageAnalysisOpen(true);
  }, []);
  useEffect(() => {
    if (usageAnalysisOpen || !usageReturn.current) return;
    const previous = usageReturn.current;
    const frame = requestAnimationFrame(() => {
      if (settingsScroll.current) settingsScroll.current.scrollTop = previous.scrollTop;
      previous.trigger.focus({ preventScroll: true });
      usageReturn.current = null;
    });
    return () => cancelAnimationFrame(frame);
  }, [usageAnalysisOpen]);
  const [busy, setBusy] = useState<string | null>(null);
  const saveInFlightRef = useRef(false);
  const [loadFailed, setLoadFailed] = useState(false);
  const [configRepairNotice, setConfigRepairNotice] = useState<{ tone: "info" | "success" | "error"; text: string } | null>(null);
  const [systemSettingsOpen, setSystemSettingsOpen] = useState(false);
  const [navRequest, setNavRequest] = useState<{ page: SettingsPageId; seq: number } | null>(null);
  const handleOpenStorageCleanup = useCallback(() => {
    setSystemSettingsOpen(false);
    setUsageAnalysisOpen(false);
    setNavRequest((prev) => ({ page: "storageCleanup", seq: (prev?.seq ?? 0) + 1 }));
  }, []);
  const popupContainer = modalContainer ?? null;
  const noticeController = useAppNoticeController();
  const confirmationController = useConfirmationController();
  const setNotice = noticeController.set;
  const setConfirmation = confirmationController.set;
  const latestConfigApplyRef = useRef(status.configApply);
  latestConfigApplyRef.current = status.configApply;
  const notifyConfigApply = useCallback((
    next: import("./App.types").ConfigApplyStatus,
    extraText = "",
  ) => {
    if (next.state === "failed") {
      // 配置应用失败统一由 ConfigApplyErrorToast 以 danger Toast 展示，避免重复提示。
      const note = extraText.replace(/^；/, "").trim();
      if (note) setNotice({ tone: "info", text: note });
      return;
    }
    const notice = configApplyNotice(next);
    setNotice(extraText ? { ...notice, text: `${notice.text}${extraText}` } : notice);
  }, [setNotice]);
  const handleModelSelectionNotice = useCallback((nextNotice: import("react").SetStateAction<Notice>) => {
    const resolved = typeof nextNotice === "function"
      ? nextNotice(noticeController.getSnapshot())
      : nextNotice;
    const currentApply = latestConfigApplyRef.current;
    if (
      resolved.tone === "error" &&
      currentApply?.state === "failed" &&
      resolved.text === configApplyNotice(currentApply).text
    ) {
      return;
    }
    setNotice(resolved);
  }, [noticeController, setNotice]);
  const handleRetryConfigApply = useCallback(() => {
    void retryConfigApply();
  }, [retryConfigApply]);
  useEffect(() => {
    if (restartStatusError) setNotice({ tone: "error", text: restartStatusError });
  }, [restartStatusError, setNotice]);

  const provider = providerStatus?.provider;
  const isBusy = busy !== null;
  const configLoaded = config !== null;
  // 后台检查或旧版升级补装可能先于控制台开始。仅有进行中的任务才继续查询。
  useEffect(() => {
    if (!overlayActive || !configLoaded || olemOperationRef.current) return;
    let cancelled = false;
    let timer: number | undefined;
    async function readStatus() {
      try {
        const next = await invoke<OlemStatus>("get_olem_status");
        if (cancelled || olemOperationRef.current) return;
        setOlemStatus(next);
        if (next.installing || next.checking) timer = window.setTimeout(readStatus, 500);
      } catch (reason) {
        if (!cancelled && !olemOperationRef.current) {
          setOlemStatus((old) => ({ ...old, installing: false, checking: false, installError: errorText(reason) }));
        }
      }
    }
    void readStatus();
    return () => { cancelled = true; window.clearTimeout(timer); };
  }, [overlayActive, configLoaded]);
  const setSubagentOptimization = useCallback((enabled: boolean) => {
    updateDraft((current) => ({ ...current, subagentOptimization: enabled }));
  }, [updateDraft]);
  const runOperation = useCallback(
    async (name: string, action: () => Promise<void>) => {
      if (isBusy) return;
      setBusy(name);
      try {
        await action();
      } catch (error) {
        setNotice({ tone: "error", text: errorText(error) });
      } finally {
        setBusy(null);
      }
    },
    [isBusy, setNotice],
  );
  const operationsStatus = useMemo(
    () => ({
      running: status.running,
      codexAppVersion: status.codexAppVersion,
      clientPlatform: status.clientPlatform,
      restartRequired: status.restartRequired,
      restartInProgress: status.restartInProgress,
      maintenance: status.maintenance,
      injectionScripts: status.injectionScripts,
      olemActive: status.olemActive,
      olemStartupError: status.olemStartupError,
      olemLocalActive: status.olemLocalActive,
      subagentOptimizationActive: status.subagentOptimizationActive,
      notificationChannelsActive: status.notificationChannelsActive,
      activeNotificationChannelCount: status.activeNotificationChannelCount,
    }),
    [
      status.running,
      status.codexAppVersion,
      status.clientPlatform,
      status.restartRequired,
      status.restartInProgress,
      status.maintenance,
      status.injectionScripts,
      status.olemActive,
      status.olemStartupError,
      status.olemLocalActive,
      status.subagentOptimizationActive,
      status.notificationChannelsActive,
      status.activeNotificationChannelCount,
    ],
  );
  const {
    subagentModelOptions,
    modelState,
    modelEditorState,
    officialOnly,
    setModelState,
    modelPickerVisible,
    modelPickerLoading,
    setModelPickerVisible,
    beginModelPickerLoad,
    completeModelPickerLoad,
    customModelInput,
    modelInputError,
    modelSyncWarning,
    draftAutoReviewSupported,
    setDraftAutoReviewSupported,
    draftModelSet,
    draftModelContexts,
    updateDraftModelContext,
    draftReasoningEfforts,
    draftModelUltrafast,
    updateDraftModelUltrafast,
    reasoningEffortAutoByModel,
    modelPickerReasoningCapabilities,
    updateDraftReasoningEffort,
    resetDraftReasoningEffort,
    draftManualThirdPartyModelKeys,
    thirdPartyModelOptions,
    toggleDraftModel,
    deleteDraftThirdPartyModel,
    updateCustomModelInput,
    addCustomModel,
    saveModelSelection,
  } = useModelSelection({
    config,
    currentProvider: provider ?? null,
    officialAccountAvailable: status.officialAccountAvailable === true,
    runOperation,
    applyConfigResult: (result) => applyCommandResult(result, adoptRouteConfig),
    setNotice: handleModelSelectionNotice,
  });
  const {
    automaticallyChecking,
    updateResult,
    updateCheck,
    downloadedUpdate,
    checkForUpdates,
  } = useAppUpdates({
    active: overlayActive,
    embedded,
    configLoaded,
    codeyUpdatePolicy: persistedConfigRef.current?.codeyUpdatePolicy ?? "stable",
    isBusy,
    setBusy,
    setNotice,
    setConfirmation,
    beforeInstall: async () => {
      if (config && dirty) await persist(config);
    },
  });

  useEffect(() => {
    void load();
    return () => {
      loadGenerationRef.current += 1;
    };
  }, []);

  const refreshPluginRoutesRef = useRef<() => void>(() => undefined);
  refreshPluginRoutesRef.current = () => {
    void invoke<{
      config: Config;
      providerStatus?: ProviderStatus;
      modelState?: ModelState;
    }>("load_codey_config")
      .then((result) => {
        const merged = adoptRouteConfig(result.config);
        if (!merged) return;
        setDirty(merged.dirty);
        if (result.providerStatus) setProviderStatus(result.providerStatus);
        if (result.modelState) setModelState(result.modelState);
      })
      .catch((error) => setNotice({
        tone: "error",
        text: `未能刷新插件线路：${errorText(error)}。请重新加载设置页面；已完成的插件操作无需重复。`,
      }));
  };
  useEffect(() => {
    const refresh = () => refreshPluginRoutesRef.current();
    window.addEventListener("codey:plugin-routes-changed", refresh);
    return () => window.removeEventListener("codey:plugin-routes-changed", refresh);
  }, []);

  async function load() {
    const generation = ++loadGenerationRef.current;
    const current = () => generation === loadGenerationRef.current;
    setLoadFailed(false);
    const timer = window.setTimeout(() => {
      if (!current()) return;
      setLoadFailed(true);
      setNotice({ tone: "error", text: "加载配置超时，请重新检查" });
    }, CONFIG_LOAD_TIMEOUT_MS);
    try {
      const result = await invoke<{
        config: Config;
        modelState?: ModelState;
        startupError?: string;
        configLoadError?: string;
        officialAccountAvailable?: boolean;
        providerStatus?: ProviderStatus;
        olemStatus?: OlemStatus;
      }>("load_codey_config");
      window.clearTimeout(timer);
      if (!current()) return;
      setLoadFailed(false);
      setPersistedConfig(result.config);
      setProviderStatus(result.providerStatus ?? null);
      if (!result.providerStatus) throw new Error("未能读取当前服务配置，请重新检查");
      if (typeof result.officialAccountAvailable === "boolean") {
        setStatus((currentStatus) => ({
          ...currentStatus,
          officialAccountAvailable: result.officialAccountAvailable,
        }));
      }
      setOlemStatus(
        result.olemStatus ?? UNKNOWN_OLEM_STATUS,
      );
      if (result.modelState) setModelState(result.modelState);
      if (!activeRef.current) {
        await refreshPluginMarketplaceStatus(current);
        if (!current()) return;
        const loadErrors = [
          result.startupError && `自动启动失败：${result.startupError}`,
          result.configLoadError,
        ].filter(Boolean);
        if (loadErrors.length > 0) {
          setNotice({ tone: "error", text: loadErrors.join("；") });
        }
        return;
      }
      const [next] = await Promise.all([
        refreshStatusForLoad(),
        refreshPluginMarketplaceStatus(current),
      ]);
      if (!current()) return;
      const startupError = next.startupError || result.startupError;
      const loadErrors = [
        startupError && `自动启动失败：${startupError}`,
        result.configLoadError,
      ].filter(Boolean);
      if (loadErrors.length > 0) {
        setNotice({ tone: "error", text: loadErrors.join("；") });
      } else if (next.restartRequired) {
        setNotice({ tone: "info", text: "已保存的配置需重启 Codex 后生效" });
      } else if (!next.running) {
        setNotice({ tone: "info", text: "Codey 运行时已就绪" });
      }
    } catch (error) {
      window.clearTimeout(timer);
      if (!current()) return;
      setLoadFailed(true);
      setNotice({ tone: "error", text: errorText(error) });
    }
  }

  async function refreshPluginMarketplaceStatus(isCurrent: () => boolean = () => true) {
    try {
      const next = await withTimeout(
        invoke<PluginMarketplaceStatus>("plugin_marketplace_status"),
        PLUGIN_MARKETPLACE_STATUS_TIMEOUT_MS,
        "插件市场状态查询超时",
      );
      if (!isCurrent()) return next;
      setPluginMarketplaceStatus(next);
      return next;
    } catch (error) {
      const next: PluginMarketplaceStatus = {
        status: "error",
        needsRepair: true,
        message: errorText(error),
      };
      if (!isCurrent()) return next;
      setPluginMarketplaceStatus(next);
      return next;
    }
  }

  function changeUpdatePolicy(policy: Config["codeyUpdatePolicy"]) {
    if (!config || isBusy) return;
    if (policy !== "experimental" || config.codeyUpdatePolicy === "experimental") {
      editConfig({ ...config, codeyUpdatePolicy: policy });
      return;
    }
    setConfirmation({
      action: "enable-experimental-updates",
      title: "切换到实验版更新？",
      description: "实验版尚未经过充分验证，可能出现功能异常、启动失败或数据兼容问题。请先备份重要数据，避免在关键工作环境使用。确认并保存设置后生效；取消会保留原设置。",
      confirmLabel: "了解风险，使用实验版",
      run: () => updateDraft((current) => ({ ...current, codeyUpdatePolicy: policy })),
    });
  }

  async function persist(next: Config) {
    if (retryStatusCodesDraft?.error) {
      throw new Error(`请在「线路与模型」的高级设置中修正重试状态码。${retryStatusCodesDraft.error}`);
    }
    const submittedDraft = config;
    const result = await invoke<{
      config: Config;
      providerStatus?: ProviderStatus;
      modelState?: ModelState;
      configApply?: import("./App.types").ConfigApplyStatus | null;
      restartRequired?: boolean;
      modelHotReloaded?: boolean;
      modelHotReloadError?: string;
      routeRequestLogHotReloaded?: boolean;
      routeRequestLogHealth?:
        | "not_applicable"
        | "unchanged"
        | "enabled"
        | "disabled"
        | "superseded"
        | "failed";
      routeRequestLogHotReloadError?: string;
      subagentConfigHotReloaded?: boolean;
      subagentConfigRepaired?: boolean;
      subagentConfigHealth?: string;
      subagentConfigRepairReasons?: string[];
      subagentConfigHotReloadError?: string;
      olemStatus?: OlemStatus;
    }>("save_codey_config", { config: next });
    if (!applyCommandResult(result, (incoming) => adoptSavedConfig(incoming, submittedDraft))) return result;
    setOlemStatus(
      result.olemStatus ?? UNKNOWN_OLEM_STATUS,
    );
    window.dispatchEvent(
      new CustomEvent("codey:config-changed", {
        detail: { config: result.config },
      }),
    );
    // 保存结果已包含配置、模型和重启状态；其余运行状态在后台补充。
    void refreshStatus().catch(() => undefined);
    return result;
  }

  async function persistNotificationChannels(
    current: Config,
    channels: NotificationChannel[],
    successText: string,
  ) {
    if (isBusy) return false;
    setBusy("save-notification-channel");
    try {
      const result = await persist({
        ...current,
        webhook: {
          ...current.webhook,
          channels,
        },
      });
      if (result.configApply) {
        notifyConfigApply(result.configApply);
      } else {
        setNotice({ tone: "success", text: successText });
      }
      return true;
    } catch (error) {
      setNotice({ tone: "error", text: errorText(error) });
      return false;
    } finally {
      setBusy(null);
    }
  }

  async function addNotificationChannel(channel: NotificationChannel) {
    if (!config) return false;
    const channels = config.webhook.channels.some(
      (existing) => existing.id === channel.id,
    )
      ? config.webhook.channels
      : [...config.webhook.channels, channel];
    return persistNotificationChannels(
      config,
      channels,
      "通知渠道已保存，自动通知已生效",
    );
  }

  async function updateNotificationChannel(
    channelId: string,
    patch: Partial<NotificationChannel>,
  ) {
    if (!config) return false;
    const channels = config.webhook.channels.map((channel) =>
      channel.id === channelId ? { ...channel, ...patch } : channel,
    );
    return persistNotificationChannels(
      config,
      channels,
      "通知渠道已更新，自动通知已生效",
    );
  }

  async function removeNotificationChannel(channelId: string) {
    if (!config) return false;
    const channels = config.webhook.channels.filter(
      (channel) => channel.id !== channelId,
    );
    return persistNotificationChannels(
      config,
      channels,
      "通知渠道已删除",
    );
  }

  async function syncCurrentProvider() {
    if (!config || isBusy) return;
    const nativeMode = config?.localRouterEnabled === false;
    const shouldPersistNativeToggle = Boolean(
      nativeMode && dirty && isOnlyNativeRouterToggle(config),
    );
    if (dirty && !shouldPersistNativeToggle) return;
    await runOperation("sync-provider", async () => {
      if (shouldPersistNativeToggle) {
        await persist(config);
      }
      const session = nativeMode
        ? beginModelPickerLoad(provider?.official ? null : provider?.id ?? null, false)
        : 0;
      try {
        const result = await invoke<{
          config: Config;
          providerStatus: ProviderStatus;
          modelState: ModelState;
          configApply?: import("./App.types").ConfigApplyStatus | null;
          restartRequired?: boolean;
        }>("sync_current_provider");
        applyRouteResult(result);
        if (nativeMode) {
          completeModelPickerLoad(
            session,
            result.providerStatus.provider.official
              ? result.modelState
              : { ...result.modelState, officialModels: [], officialModelIds: [] },
            "",
            result.providerStatus.provider.official ? null : result.providerStatus.provider.id,
          );
        }
        setNotice({
          tone: result.restartRequired ? "info" : "success",
          text: nativeMode
            ? `已同步当前线路「${result.providerStatus.provider.name}」，请勾选要启用的模型`
            : result.restartRequired
              ? "已重新读取 Codex 配置，重启后应用当前线路"
              : "已重新读取 Codex 配置",
        });
      } catch (error) {
        if (nativeMode) {
          completeModelPickerLoad(
            session,
            provider?.official
              ? savedOfficialModelState(config, provider.id, modelState)
              : { ...modelState, officialModels: [], officialModelIds: [] },
            `自动同步失败：${errorText(error)}。请重试以读取当前账号可用模型。`,
            provider?.official ? null : provider?.id ?? null,
          );
        }
        throw error;
      }
    });
  }

  function applyCommandResult(
    result: ConfigCommandResult,
    adoptConfig: (incoming: Config) => { dirty: boolean } | null,
  ) {
    const applied = applyConfigCommandResult(result, {
      adoptConfig, acceptConfigApply, setDirty, setProviderStatus, setModelState, setStatus,
    });
    if (applied && result.configApply) {
      latestConfigApplyRef.current = result.configApply;
    }
    return applied;
  }

  function applyRouteResult(result: ConfigCommandResult) {
    if (!applyCommandResult(result, adoptRouteConfig)) return false;
    window.dispatchEvent(
      new CustomEvent("codey:config-changed", {
        detail: { config: result.config },
      }),
    );
    return true;
  }

  async function saveRoute(route: Profile) {
    if (!config) return false;
    let saved = false;
    await runOperation("save-route", async () => {
      const routeExists = config.profiles.some(
        (profile) => profile.id === route.id,
      );
      const nextConfig = {
        ...config,
        profiles: routeExists
          ? config.profiles.map((profile) =>
              profile.id === route.id ? route : profile
            )
          : [...config.profiles, route],
      };
      const result = await persist(nextConfig);
      saved = true;
      if (result.configApply) {
        notifyConfigApply(result.configApply);
        return;
      }
      setNotice({
        tone: result.restartRequired ? "info" : "success",
        text: result.restartRequired
          ? `线路「${route.name}」已保存，重启 Codex 后注册新的接入配置`
          : `线路「${route.name}」已保存，模型选择器已刷新`,
      });
    });
    return saved;
  }

  async function setRouteEnabled(routeId: string, enabled: boolean) {
    if (!config || dirty || isBusy || !config.localRouterEnabled) return false;
    const route = config.profiles.find((profile) => profile.id === routeId);
    if (!route) return false;
    let saved = false;
    await runOperation("set-route-enabled", async () => {
      const result = await invoke<{
        config: Config;
        providerStatus?: ProviderStatus;
        modelState: ModelState;
        configApply?: import("./App.types").ConfigApplyStatus | null;
        restartRequired?: boolean;
        modelHotReloadError?: string;
        subagentConfigHotReloadError?: string;
      }>("set_route_enabled", {
        routeId,
        enabled,
        expectedRevision: config.settingsRevision,
      });
      applyRouteResult(result);
      saved = true;
      if (result.configApply) {
        notifyConfigApply(result.configApply);
        return;
      }
      const reloadError = result.modelHotReloadError || result.subagentConfigHotReloadError;
      setNotice({
        tone: reloadError || result.restartRequired ? "info" : "success",
        text: `线路「${route.name}」已${enabled ? "启用" : "停用"}${reloadError
          ? `，部分运行配置未更新：${reloadError}`
          : result.restartRequired ? "，重启 Codex 后完全生效" : ""}`,
      });
    });
    return saved;
  }

  async function reorderRoute(sourceId: string, targetId: string) {
    if (!config || dirty || isBusy || !config.localRouterEnabled) return;
    const profiles = [...config.profiles];
    const sourceIndex = profiles.findIndex((profile) => profile.id === sourceId);
    const targetIndex = profiles.findIndex((profile) => profile.id === targetId);
    if (sourceIndex < 0 || targetIndex < 0 || sourceIndex === targetIndex) return;
    if ((profiles[sourceIndex].enabled === false) !== (profiles[targetIndex].enabled === false)) return;
    profiles.splice(targetIndex, 0, profiles.splice(sourceIndex, 1)[0]);
    await runOperation("reorder-routes", async () => {
      const result = await persist({ ...config, profiles });
      if (result.configApply) {
        notifyConfigApply(result.configApply);
      } else {
        setNotice({ tone: "success", text: "线路顺序已保存" });
      }
    });
  }

  async function reorderRouteModels(routeId: string, models: string[]) {
    if (!config || dirty || isBusy || !config.localRouterEnabled) return;
    const route = config.profiles.find((profile) => profile.id === routeId);
    if (!route) return;
    await runOperation("reorder-route-models", async () => {
      const result = await invoke<{
        config: Config;
        modelState: ModelState;
        configApply?: import("./App.types").ConfigApplyStatus | null;
        restartRequired?: boolean;
      } & ModelRuntimeUpdate>("reorder_route_models", {
        routeId,
        models,
        expectedRevision: config.settingsRevision,
      });
      applyRouteResult(result);
      // 顺序调整即时生效，不按重启状态提示；只有推送到选择器失败时才提醒。
      if (result.configApply) {
        notifyConfigApply(result.configApply);
      } else {
        setNotice(
          result.modelHotReloadError
            ? {
                tone: "info",
                text: `模型顺序已保存，但模型列表未刷新：${result.modelHotReloadError}`,
              }
            : { tone: "success", text: "模型顺序已保存" },
        );
      }
    });
  }

  async function deleteRoute(routeId: string) {
    if (!config || dirty) return;
    await runOperation("delete-route", async () => {
      const result = await invoke<{
        config: Config;
        providerStatus: ProviderStatus;
        modelState: ModelState;
        configApply?: import("./App.types").ConfigApplyStatus | null;
        restartRequired?: boolean;
        modelHotReloaded?: boolean;
      }>("delete_route", {
        routeId,
        expectedRevision: config.settingsRevision,
      });
      applyRouteResult(result);
      if (result.configApply) {
        notifyConfigApply(result.configApply);
        return;
      }
      setNotice({
        tone: result.modelHotReloaded === false ? "info" : "success",
        text: "线路已删除，相关模型已从选择器移除",
      });
    });
  }

  function requestDeleteRoute(routeId: string) {
    if (!config) return;
    const persisted = persistedConfigRef.current;
    const persistedRoute = persisted?.profiles.some(
      (profile) => profile.id === routeId,
    );
    if (!persistedRoute) {
      const profiles = config.profiles.filter((profile) => profile.id !== routeId);
      if (profiles.length === 0) return;
      const next = {
        ...config,
        activeProfileId:
          config.activeProfileId === routeId
            ? profiles[0].id
            : config.activeProfileId,
        profiles,
      };
      editConfig(next);
      return;
    }
    if (dirty) {
      setNotice({ tone: "info", text: "请先保存或放弃当前更改，再删除已保存线路" });
      return;
    }
    const route = config.profiles.find((profile) => profile.id === routeId);
    setConfirmation({
      action: "delete-route",
      title: `删除线路「${route ? prefixedRouteName(route) : "未命名线路"}」？`,
      description: "该线路及其模型选择会立即从对话模型选择器移除。此操作无法撤销。",
      confirmLabel: "删除线路",
      run: () => void deleteRoute(routeId),
    });
  }

  async function fetchRouteModels(route: Profile) {
    if (!config) return;
    const nativeMode = !config.localRouterEnabled;
    if (nativeMode) {
      await syncCurrentProvider();
      return;
    }
    await runOperation("fetch-route-models", async () => {
      const savedConfig = config;
      const savedRoute = savedConfig.profiles.find((profile) => profile.id === route.id);
      if (!savedRoute) throw new Error("找不到要同步模型的线路");
      const session = beginModelPickerLoad(
        savedRoute.id,
        savedRoute.supportsAutoReview === true,
      );
      try {
        const result = await invoke<{
          config: Config;
          providerStatus: ProviderStatus;
          modelState: ModelState;
          routeModelState: ModelState;
          models: string[];
          configApply?: import("./App.types").ConfigApplyStatus | null;
          restartRequired?: boolean;
          modelHotReloaded?: boolean;
        }>("fetch_route_models", {
          routeId: savedRoute.id,
          expectedRevision: savedConfig.settingsRevision,
        });
        applyRouteResult(result);
        completeModelPickerLoad(
          session,
          savedRoute.authMode === "officialAccount"
            ? result.routeModelState
            : { ...result.routeModelState, officialModels: [], officialModelIds: [] },
          "",
          savedRoute.id,
          result.config.profiles.find((profile) => profile.id === savedRoute.id)
            ?.supportsAutoReview === true,
        );
      } catch (error) {
        const warning = savedRoute.authMode === "officialAccount"
          ? `自动同步失败：${errorText(error)}。请重试以读取当前账号可用模型。`
          : `自动同步失败：${errorText(error)}。仍可手动录入当前线路支持的模型 ID。`;
        const providerId = routeProviderId(savedRoute);
        const savedTiers = modelSetting(savedConfig.upstreamSpeedTiersByProvider, providerId);
        const syncedUltrafastModels = savedRoute.officialSiwc
          ? []
          : savedTiers
            ? Object.entries(savedTiers).filter(([, tiers]) =>
              tiers.additional_speed_tiers?.includes("ultrafast") ||
              tiers.service_tiers?.some((tier) => tier.id === "ultrafast") ||
              tiers.default_service_tier === "ultrafast").map(([model]) => model)
            : savedRoute.id === savedConfig.activeProfileId ? modelState.syncedUltrafastModels : undefined;
        const fallback = savedRoute.authMode === "officialAccount"
          ? savedOfficialModelState(savedConfig, providerId, modelState)
          : thirdPartyRouteModelState(savedConfig, savedRoute, modelState);
        completeModelPickerLoad(
          session,
          { ...fallback, syncedUltrafastModels },
          warning,
          savedRoute.id,
          savedRoute.supportsAutoReview === true,
        );
        setNotice({
          tone: "error",
          text: savedRoute.authMode === "officialAccount" ? "官方模型同步失败" : "模型同步失败，已打开手动配置",
        });
      }
    });
  }

  async function saveOfficialRouteSettings(
    routeId: string,
    models: string[],
    showAccountUsageInHeader: boolean,
    enabled: boolean,
    modelContexts: Record<string, import("./App.types").ModelContextConfig> | undefined,
    upstreamProxy?: string,
    routeSettings?: {
      accountId: string;
      routeName: string;
      routeShortName: string;
      baseUrl: string;
      maxConcurrency: number;
    },
  ) {
    if (!config) return false;
    const profile = config.profiles.find((candidate) => candidate.id === routeId);
    if (!profile || profile.authMode !== "officialAccount") return false;
    if (models.length === 0) {
      setNotice({ tone: "info", text: "官方账号线路至少需要保留一个模型" });
      return false;
    }
    let saved = false;
    await runOperation("save-official-route-settings", async () => {
      const modelResult = await invoke<{
        config: Config;
        modelState: ModelState;
        configApply?: import("./App.types").ConfigApplyStatus | null;
        restartRequired?: boolean;
        modelHotReloaded?: boolean;
        customContextsRestored?: boolean;
      } & import("./App.types").OfficialAccountsResult>("save_official_route_models", {
        routeId,
        models,
        ...(modelContexts === undefined ? {} : { modelContexts }),
        enabled,
        showAccountUsageInHeader,
        // undefined 表示保持现状（如只同步模型），空字符串表示清除代理。
        ...(upstreamProxy === undefined ? {} : { upstreamProxy }),
        // 账号连接设置与线路选项一并保存，避免重复派生和热更新。
        ...(routeSettings
          ? {
              accountId: routeSettings.accountId,
              routeName: routeSettings.routeName,
              routeShortName: routeSettings.routeShortName,
              baseUrl: routeSettings.baseUrl,
              maxConcurrency: routeSettings.maxConcurrency,
            }
          : {}),
      });
      // 旧响应已被配置版本检查拒绝时，也不能回写账号缓存或关闭当前草稿。
      if (!applyRouteResult(modelResult)) return;
      if (routeSettings) handleOfficialAccountsChanged(modelResult);
      saved = true;
      if (modelResult.configApply) {
        notifyConfigApply(modelResult.configApply, customContextRestoredNote(modelResult));
        return;
      }
      const restartNote = modelResult.restartRequired
        ? "，重启 Codex 后完全生效"
        : "，模型与额度展示已更新";
      setNotice({
        tone:
          modelResult.restartRequired || modelResult.customContextsRestored
            ? "info"
            : "success",
        text: `官方账号设置已保存${restartNote}${customContextRestoredNote(modelResult)}`,
      });
    });
    return saved;
  }

  async function setRouteDefaultModel(routeId: string, model: string) {
    if (!config) return;
    const profile = config.profiles.find((candidate) => candidate.id === routeId);
    if (!profile) return;
    const enabledModels = enabledModelsForRoute(config, profile, modelState.officialModelIds);
    if (!includesModelId(enabledModels, model)) {
      setNotice({ tone: "error", text: `模型 ${model} 不属于该线路` });
      return;
    }
    await runOperation("save-default-model", async () => {
      const result = await invoke<{
        config: Config;
        modelState: ModelState;
        configApply?: import("./App.types").ConfigApplyStatus | null;
        restartRequired?: boolean;
      }>("save_default_model", {
        routeId,
        model,
      });
      applyRouteResult(result);
      if (result.configApply) {
        notifyConfigApply(result.configApply);
        return;
      }
      setNotice({
        tone: result.restartRequired ? "info" : "success",
        text: `已将全局默认模型设为「${profile.name} / ${model}」`,
      });
    });
  }

  async function saveCurrent() {
    if (!config || !dirty || saveInFlightRef.current) return;
    saveInFlightRef.current = true;
    const submitted = config;
    try {
      await runOperation("save", async () => {
        const retryCountChanged =
          persistedConfigRef.current?.streamMaxRetries !== submitted.streamMaxRetries;
        const result = await persist(submitted);
        if (result.configApply) {
          notifyConfigApply(result.configApply);
          return;
        }
        const subagentHotReloaded = Boolean(result.subagentConfigHotReloaded);
        const subagentHotReloadFailed = Boolean(result.subagentConfigHotReloadError);
        const subagentNote = subagentUpdateNote(result);
        const subagentConfigRepaired = Boolean(result.subagentConfigRepaired);
        const requestLogHealth = result.routeRequestLogHealth;
        const requestLogHotReloadFailed = requestLogHealth === "failed";
        const requestLogSuperseded = requestLogHealth === "superseded";
        const restartSuffix = result.restartRequired
          ? "；其他启动参数将在重启 Codex 后生效"
          : "";
        let noticeTone: "success" | "info" | "error" =
          result.restartRequired || subagentHotReloadFailed ? "info" : "success";
        let noticeText = result.restartRequired && !subagentNote
          ? "Codey 设置已保存，启动参数将在重启 Codex 后生效"
          : "Codey 设置已保存";
        if (subagentConfigRepaired) {
          noticeText = "Codey 设置已保存；子代理配置已同步";
        } else if (subagentHotReloaded) {
          noticeText = "Codey 设置已保存；子代理配置已实时更新";
        }
        if (requestLogHotReloadFailed) {
          noticeTone = "error";
          noticeText = `Codey 设置已保存；${result.routeRequestLogHotReloadError || "请求日志记录未能实时更新"}`;
        } else if (requestLogSuperseded) {
          noticeTone = "info";
          noticeText = `Codey 设置已保存；${result.routeRequestLogHotReloadError || "请求日志配置被更新的设置取代，请确认当前开关状态"}`;
        } else if (requestLogHealth === "enabled") {
          noticeText = `Codey 设置已保存；请求日志记录已实时开启，无需重启${restartSuffix}`;
        } else if (requestLogHealth === "disabled") {
          noticeText = `Codey 设置已保存；请求日志记录已实时关闭，无需重启${restartSuffix}`;
        }
        if (retryCountChanged && result.restartRequired) {
          noticeText = "Codey 设置已保存；会话重试次数将在重启 Codex 后生效";
        }
        if (subagentNote) {
          noticeText += `；${subagentNote}`;
          if (noticeTone === "success") noticeTone = "info";
        }
        setNotice({ tone: noticeTone, text: noticeText });
      });
    } finally {
      saveInFlightRef.current = false;
    }
  }

  function discardSettings() {
    olemDraftGeneration.current += 1;
    discardDraft();
  }

  function closeSettings() {
    if (isBusy) return;
    discardSettings();
    setModelPickerVisible(false);
    setUsageAnalysisOpen(false);
    usageReturn.current = null;
    setConfirmation(null);
    onClose?.();
  }

  function requestCloseSettings() {
    if (isBusy) return;
    if (!dirty) {
      closeSettings();
      return;
    }
    setConfirmation({
      action: "discard-settings-changes",
      title: "放弃未保存的更改？",
      description: "关闭后将丢弃尚未保存的配置修改。你可以取消关闭，继续编辑或保存。",
      confirmLabel: "放弃更改并关闭",
      run: closeSettings,
    });
  }

  function askRestartCodex() {
    if (restartStatusError) {
      void runOperation("restart", async () => {
        const next = await refreshStatus();
        setNotice({
          tone: next.startupError ? "error" : "info",
          text: next.startupError || (next.restartInProgress
            ? "Codex 仍在重启，请稍候"
            : next.running ? "Codex 已运行" : "Codex 未运行"),
        });
      });
      return;
    }
    setConfirmation({
      action: "restart",
      title: "重启 Codex？",
      description:
        "当前 Codex 客户端将被关闭并由 Codey 自动重新拉起，正在执行的本地任务会被中断。",
      confirmLabel: "重启 Codex",
      run: () => void restartCodex(),
    });
  }

  function askRemoveNotificationChannel(channel: NotificationChannel) {
    const channelName = getNotificationChannelDefinition(channel.kind).addLabel;
    setConfirmation({
      action: "delete-notification-channel",
      title: `删除${channelName}通知渠道？`,
      description:
        "将立即移除这个通知渠道，删除后不会再接收自动通知。",
      confirmLabel: "删除渠道",
      run: () => void removeNotificationChannel(channel.id),
    });
  }

  async function restartCodex() {
    if (!config) return;
    await runOperation("restart", async () => {
      if (dirty) await persist(config);
      setNotice({
        tone: "info",
        text: "正在重启 Codex，Codey 将自动重新拉起客户端…",
      });
      try {
        await withTimeout(invoke("restart_codey"), 10_000,
          "重启请求超时，暂时无法确认执行状态，请点击重新查询状态");
      } catch (error) {
        setRestartStatusError("暂时无法确认重启请求的执行状态，请点击重新查询状态");
        throw error;
      }
      markRestartInProgress();
    });
  }

  async function repairPluginMarketplace() {
    await runOperation("repair-plugin-marketplace", async () => {
      const result = await withTimeout(
        invoke<PluginMarketplaceStatus>("repair_plugin_marketplace"),
        30_000,
        "插件市场修复超时，请稍后重试",
      );
      setPluginMarketplaceStatus(result);
      if (result.status === "ready") {
        setNotice({
          tone: "success",
          text:
            result.configChanged ||
            result.initializedRemote ||
            result.configuredRemote
              ? "插件市场已修复并立即生效，无需重启 Codex"
              : "插件市场状态正常，无需修改",
        });
        return;
      }
      setNotice({
        tone: "error",
        text: "插件市场仍有缺失项，请检查本地市场文件后重试",
      });
    });
  }

  function askRepairCodexConfig() {
    if (isBusy) return;
    setConfirmation({
      action: "repair-codex-config",
      title: "修复 Codex 配置？",
      description: "将检查配置文件及相关路径，修改已有配置前自动备份，并修复能够确认的问题。修复成功后，请从 Codey 重启 Codex 使修改生效。",
      confirmLabel: "确认修复",
      run: () => void repairCodexConfig(),
    });
  }

  function askRemoveOlem() {
    if (
      isBusy ||
      olemOperationRef.current ||
      olemStatus.installing ||
      olemStatus.checking ||
      !olemStatus.available ||
      olemStatus.userConfigured ||
      olemStatus.runningVersion
    ) return;
    setConfirmation({
      action: "remove-olem",
      title: "移除 Codey 管理的 Olem？",
      description: "将删除 Codey 应用状态目录中的 Olem 安装包和版本记录，不会删除你选择的本地 Olem、项目文件或 Codex 配置。当前配置必须已关闭 Olem，且 Codex 不能仍在使用它。",
      confirmLabel: "移除安装",
      run: () => void removeOlem(),
    });
  }

  function askUnmanageOlem() {
    if (
      isBusy ||
      olemOperationRef.current ||
      olemStatus.installing ||
      olemStatus.checking ||
      olemStatus.detectionFailed ||
      olemStatus.externalOlem !== true
    ) return;
    const scope = "Codex 全局配置及所有已信任项目配置";
    setConfirmation({
      action: "unmanage-olem",
      title: "取消外部 Olem 纳管？",
      description: `将从 ${scope}中移除可识别的外部 Olem 服务与会话钩子，不会删除 Olem 程序、项目文件或其他 MCP 服务。${status.running ? "当前运行中的 Codex 需要重启后生效。" : "完成后可以选择 Codey 管理或本地 Olem。"}`,
      confirmLabel: "取消外部纳管",
      run: () => void unmanageOlem(),
    });
  }

  async function repairCodexConfig() {
    await runOperation("repair-codex-config", async () => {
      const report = (notice: { tone: "info" | "success" | "error"; text: string }) => {
        setConfigRepairNotice(notice);
        setNotice(notice);
      };
      report({ tone: "info", text: "正在检查并修复 Codex 配置…" });
      try {
        const result = await invoke<{
          message: string;
          configPath: string;
          repaired: boolean;
          backupPath?: string | null;
        }>("repair_codex_config");
        const summary = result.message || (result.repaired
          ? "Codex 配置已修复"
          : "Codex 配置检查通过，无需修改");
        report({
          tone: "success",
          text: [result.repaired ? "修复成功，请从 Codey 重启 Codex 使修改生效。" : null, summary, `配置文件：${result.configPath}`, result.backupPath ? `备份文件：${result.backupPath}` : null].filter(Boolean).join("\n"),
        });
      } catch (error) {
        report({ tone: "error", text: `Codex 配置修复未完成：${errorText(error)}。请查看 Codey 错误日志；连接中断时可重新检查执行结果。` });
      }
    });
  }

  const handleCloseSettings = useStableEvent(requestCloseSettings);
  const handleSaveCurrent = useStableEvent(() => void saveCurrent());
  const handleDiscardChanges = useStableEvent(discardSettings);
  // 仅响应设置页内的快捷键；弹窗各自管理保存动作。
  const handleSaveShortcut = useStableEvent((event: React.KeyboardEvent<HTMLElement>) => {
    if (event.key.toLowerCase() !== "s" || !(event.metaKey || event.ctrlKey) || event.shiftKey || event.altKey) return;
    if (!dirty || !(event.target as Element).closest?.(".settings-layout")) return;
    event.preventDefault();
    if (!isBusy) void saveCurrent();
  });
  const handleRepairPluginMarketplace = useStableEvent(
    () => void repairPluginMarketplace(),
  );
  const handleRestartCodex = useStableEvent(askRestartCodex);
  const handleFooterUpdateClick = useStableEvent(() => void checkForUpdates());
  const handleConfigChange = useStableEvent(editConfig);
  const handleAddNotificationChannel = useStableEvent(addNotificationChannel);
  const handleNotificationChannelChange = useStableEvent(
    updateNotificationChannel,
  );
  const handleRequestRemoveNotificationChannel = useStableEvent(
    askRemoveNotificationChannel,
  );
  const handleSubagentOptimizationChange = useStableEvent(
    (checked: boolean) => setSubagentOptimization(checked),
  );
  const handleSaveRoute = useStableEvent(saveRoute);
  const handleSetRouteEnabled = useStableEvent(setRouteEnabled);
  const handleReorderRoute = useStableEvent(reorderRoute);
  const handleReorderRouteModels = useStableEvent(reorderRouteModels);
  const handleDeleteRoute = useStableEvent(requestDeleteRoute);
  const handleFetchRouteModels = useStableEvent((route: Profile) => {
    void fetchRouteModels(route);
  });
  async function runOlemOperation(
    command: "check_olem_update" | "install_olem",
    args: Record<string, unknown> = {},
  ) {
    if (olemOperationRef.current) return false;
    olemOperationRef.current = true;
    setOlemStatus((current) => ({
      ...current,
      checking: command === "check_olem_update",
      installing: command === "install_olem",
      installError: undefined,
    }));
    try {
      let next = await invoke<OlemStatus>(command, args);
      setOlemStatus(next);
      while (next.installing || next.checking) {
        await new Promise<void>((resolve) => window.setTimeout(resolve, 500));
        next = await invoke<OlemStatus>("get_olem_status");
        setOlemStatus(next);
      }
      if (next.installError) throw new Error(next.installError);
      if (command === "install_olem") {
        if (!next.available) throw new Error("Olem 安装完成后仍不可用，请重试安装");
        if (next.userConfigured || next.detectionFailed) throw new Error("Codex 配置已变化，未启用 Olem");
        void refreshStatus().catch(() => undefined);
      }
      if (command === "check_olem_update") {
        setNotice({
          tone: "success",
          text: next.latestVersion ? `发现 Olem 更新 v${next.latestVersion}` : "Olem 已是最新版本",
        });
      }
      return true;
    } catch (error) {
      const message = errorText(error);
      setOlemStatus((current) => ({
        ...current,
        checking: false,
        installing: false,
        installError: message,
      }));
      setNotice({ tone: "error", text: `Olem 操作失败：${message}` });
      return false;
    } finally {
      olemOperationRef.current = false;
    }
  }

  async function removeOlem() {
    if (olemOperationRef.current) return;
    olemOperationRef.current = true;
    try {
      await runOperation("remove-olem", async () => {
        const next = await invoke<OlemStatus>("remove_olem");
        setOlemStatus(next);
        await refreshStatus().catch(() => undefined);
        setNotice({ tone: "success", text: "Codey 管理的 Olem 已移除" });
      });
    } finally {
      olemOperationRef.current = false;
    }
  }

  async function unmanageOlem() {
    if (olemOperationRef.current) return;
    olemOperationRef.current = true;
    try {
      await runOperation("unmanage-olem", async () => {
        const result = await invoke<OlemUnmanageResult>("unmanage_olem");
        setOlemStatus(result.status);
        if (result.restartRequired) {
          setStatus((current) => ({ ...current, restartRequired: true }));
        }
        setNotice({
          tone: "success",
          text: config?.olemLocal && config.olemEnabled
            ? "已移除外部配置，请确认本地 Olem 的验证状态，再重启 Codex"
            : result.restartRequired
              ? "外部 Olem 已取消纳管，重启 Codex 后生效"
              : "外部 Olem 已取消纳管，可以选择新的 Olem 来源",
        });
      });
    } finally {
      olemOperationRef.current = false;
    }
  }

  const handleToggleOlem = useStableEvent(async (checked: boolean, source?: { localPath: string | null }) => {
    const generation = olemDraftGeneration.current;
    let local = config?.olemLocal ?? null;
    if (source) {
      local = source.localPath
        ? await invoke<LocalOlem>("verify_local_olem", { path: source.localPath })
        : null;
    }
    if (checked && !local && !olemStatus.available) {
      const installed = await runOlemOperation("install_olem");
      if (!installed) return false;
    }
    // 下载可以继续完成，但不能重新启用用户已经放弃的设置。
    if (generation !== olemDraftGeneration.current || !activeRef.current) return false;
    updateDraft((current) => ({ ...current, olemEnabled: checked, olemLocal: local }));
    return true;
  });
  const handleCheckOlemUpdate = useStableEvent(async () =>
    runOlemOperation("check_olem_update"));
  const handleUpdateOlem = useStableEvent(async () => {
    if (!olemStatus.latestVersion) return;
    await runOlemOperation("install_olem", { version: olemStatus.latestVersion });
  });

  const handleToggleLocalRouter = useStableEvent((checked: boolean) => {
    if (!config) return;
    const discardInvalidCodes = !checked && Boolean(retryStatusCodesDraft?.error);
    editConfig({
      ...config,
      localRouterEnabled: checked,
    });
    setNotice({
      tone: "info",
      text: checked
        ? "保存并重启 Codex 后开启本地路由"
        : `${discardInvalidCodes ? "无效的重试状态码已恢复为保存值。" : ""}保存并重启 Codex 后关闭本地路由`,
    });
  });
  const handleToggleRouteRequestLog = useStableEvent((checked: boolean) => {
    if (!config) return;
    editConfig({
      ...config,
      routeRequestLog: {
        ...config.routeRequestLog,
        enabled: checked,
        ...(checked ? { backend: "sqlite" as const } : {}),
      },
    });
    setNotice({
      tone: "info",
      text: checked
        ? "保存后开启日志记录，无需重启"
        : "保存后关闭日志记录，无需重启",
    });
  });
  const handleOfficialAccountsChanged = useStableEvent(
    (result: import("./App.types").OfficialAccountsResult) => {
      rememberOfficialAccounts(result);
      if (result.config) {
        applyRouteResult({
          config: result.config,
          modelState: result.modelState,
          restartRequired: result.restartRequired,
          configApply: result.configApply,
        });
      }
      if (typeof result.officialAccountAvailable === "boolean") {
        setStatus((current) => ({
          ...current,
          officialAccountAvailable: result.officialAccountAvailable,
        }));
      }
    },
  );
  const handleNotice = useStableEvent(
    (notice: { tone: "success" | "info" | "error"; text: string }) => setNotice(notice),
  );
  const handleSaveOfficialRouteSettings = useStableEvent(
    saveOfficialRouteSettings,
  );
  const handleSetRouteDefaultModel = useStableEvent(
    (routeId: string, model: string) => {
      void setRouteDefaultModel(routeId, model);
    },
  );
  const handleRepairCodexConfig = useStableEvent(askRepairCodexConfig);
  const handleRemoveOlem = useStableEvent(askRemoveOlem);
  const handleUnmanageOlem = useStableEvent(askUnmanageOlem);
  const handleChangeUpdatePolicy = useStableEvent(changeUpdatePolicy);
  const handleModelPickerOpenChange = useStableEvent((open: boolean) => {
    if (!isBusy || open) setModelPickerVisible(open);
  });
  if (!config || !provider) {
    const loadingContent = (
      <main className={`app-shell loading-shell${loadFailed ? " is-error" : ""}`}>
        <div className="loading-card">
          <div className="loading-mark">
            <GitBranch size={18} />
          </div>
          <div className="loading-body">
            <strong>{loadFailed ? "Codey 加载失败" : "正在载入 Codey"}</strong>
            <p>
              <NoticeLoadingText controller={noticeController} />
            </p>
            {loadFailed && (
              <div className="flex flex-wrap gap-2 mt-3.5">
                <Button variant="outline" size="sm" disabled={isBusy} onClick={handleRepairCodexConfig}>
                  {busy === "repair-codex-config" ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : <RefreshCw aria-hidden="true" />}
                  {busy === "repair-codex-config" ? "检查修复中…" : "修复 Codex 配置"}
                </Button>
                <Button variant="secondary" size="sm" disabled={isBusy} onClick={() => void runOperation("reload-config", load)}>
                  重新检查
                </Button>
              </div>
            )}
          </div>
          {!loadFailed && <LoaderCircle
            className="animate-spin loading-animate-spin"
            size={18}
            aria-hidden="true"
          />}
        </div>
        <ConfirmationDialogHost
          container={popupContainer}
          controller={confirmationController}
        />
      </main>
    );
    return embedded ? (
      <SettingsModalShell
        afterClose={onAfterClose}
        container={modalContainer}
        onCancel={handleCloseSettings}
        title="Codey 配置"
        visible={modalVisible}
      >
        {loadingContent}
      </SettingsModalShell>
    ) : (
      loadingContent
    );
  }

  const hasUpdate =
    updateCheck?.updateAvailable === true &&
    Boolean(updateCheck.selectedAsset);
  const isCheckingUpdate = busy === "check-update" || automaticallyChecking;
  const isDownloadingUpdate = busy === "download-update";
  const isInstallingUpdate = busy === "install-update";
  const autoUpdateDisabled =
    (persistedConfigRef.current?.codeyUpdatePolicy ?? config.codeyUpdatePolicy) === "off";
  const updateTooltipText = downloadedUpdate
    ? `新版本 v${downloadedUpdate.latestVersion} 已下载，点击检查更新并安装`
    : hasUpdate
      ? `发现新版本 v${updateCheck?.latestVersion}，点击重新检查并更新`
      : isCheckingUpdate
        ? "正在检查更新…"
        : updateResult?.text
          ? `${updateResult.text}（点击再次检查）`
          : autoUpdateDisabled
            ? "自动检查已关闭，点击手动检查稳定版更新"
            : "检查 Codey 在线更新";

  const codexStatusText = restartStatusError
    ? "状态未知"
    : status.restartInProgress
      ? "正在重启"
      : status.running
        ? "运行中"
        : "未运行";
  const codexStatusTone = restartStatusError
    ? "warning"
    : status.restartInProgress
      ? "pending"
      : status.running
        ? "running"
        : "stopped";

  const pinnedAnnouncement = pinnedAnnouncementFor(status.codexAppVersion);

  const brand = (
    <div className="sidebar-brand">
      <CodeyBrandMark />
      <div className="sidebar-brand-text">
        <h1>Codey</h1>
        <span>控制台</span>
      </div>
    </div>
  );

  const saving = busy === "save";
  const saveShortcut = status.clientPlatform === "macos" ? "⌘S" : "Ctrl+S";
  const saveBar = (dirty || saving) && (
    <div className="settings-save-bar" role="region" aria-label="未保存的更改">
      <span className="settings-save-bar-text" role="status">
        <span aria-hidden="true" />
        {retryStatusCodesDraft?.error ? "请修正重试状态码" : "有未保存的更改"}
      </span>
      <Button disabled={isBusy} onClick={handleDiscardChanges} size="sm" variant="ghost">
        放弃
      </Button>
      <Button
        aria-keyshortcuts={status.clientPlatform === "macos" ? "Meta+S" : "Control+S"}
        aria-label={saving ? "正在保存设置" : "保存更改"}
        disabled={isBusy || Boolean(retryStatusCodesDraft?.error)}
        loading={saving}
        onClick={handleSaveCurrent}
        size="sm"
      >
        {!saving && <Save size={14} aria-hidden="true" />}
        <span>{saving ? "保存中" : "保存更改"}</span>
        {!saving && <kbd className="settings-save-bar-kbd" aria-hidden="true">{saveShortcut}</kbd>}
      </Button>
    </div>
  );

  const restarting = busy === "restart" || (status.restartInProgress && !restartStatusError);
  const waitingForRestart = !restartStatusError && !restarting && status.restartRequired === true;
  const restartButtonText = restartStatusError
    ? "重新查询"
    : restarting ? "正在重启" : waitingForRestart ? "等待重启" : "重启";
  const restartButtonLabel = restartStatusError
    ? "重新查询状态"
    : restarting ? "正在重启 Codex"
      : waitingForRestart ? "等待重启 Codex，点击重启以应用配置"
        : status.running ? "重启 Codex" : "Codex 未运行";

  const restartButton = (
    <Button
      aria-label={restartButtonLabel}
      title={restartButtonLabel}
      className={`codex-status-action${waitingForRestart ? " is-warning" : ""}`}
      disabled={isBusy || (!restartStatusError && (status.restartInProgress || !status.running))}
      onClick={handleRestartCodex}
      size="sm"
      variant="ghost"
    >
      {restarting ? (
        <LoaderCircle className="animate-spin" size={13} aria-hidden="true" />
      ) : (
        <RefreshCw size={13} aria-hidden="true" />
      )}
      <span>{restartButtonText}</span>
    </Button>
  );

  const sidebarFooter = (
    <>
      {embedded && (
        <div className={`codex-status-card is-${codexStatusTone}`}>
          <span className="codex-status-dot" aria-hidden="true" />
          <div className="codex-status-text">
            <strong>Codex</strong>
            <span>{codexStatusText}</span>
          </div>
          {restartButton}
        </div>
      )}
      <div className="sidebar-footer-bar">
        <div className="sidebar-footer-left">
          <span className="sidebar-footer-version font-mono">
            v{status.appVersion || "0.0.1"}
            {(updateCheck?.updateAvailable === true || Boolean(downloadedUpdate)) && (
              <span
                className="ml-1.5 inline-flex shrink-0"
                role="img"
                aria-label={downloadedUpdate ? "新版本已下载，待安装" : "有新版本可用"}
                title={downloadedUpdate ? "新版本已下载，待安装" : "有新版本可用"}
              >
                <span className="size-1.5 rounded-full bg-[var(--codey-red)]" aria-hidden="true" />
              </span>
            )}
          </span>
          <Tooltip content={updateTooltipText} position="top">
            <Button
              size="icon-sm"
              variant="ghost"
              className="sidebar-footer-icon-btn"
              disabled={isBusy && !isCheckingUpdate}
              aria-label={updateTooltipText}
              onClick={handleFooterUpdateClick}
            >
              {isCheckingUpdate || isDownloadingUpdate || isInstallingUpdate ? (
                <LoaderCircle className="animate-spin" size={14} aria-hidden="true" />
              ) : downloadedUpdate ? (
                <IconCheck size={14} className="text-success" aria-hidden="true" />
              ) : hasUpdate ? (
                <span className="relative inline-flex items-center justify-center">
                  <IconCircleArrowUp size={15} className="text-primary" aria-hidden="true" />
                  <span className="absolute -top-0.5 -right-0.5 size-1.5 rounded-full bg-primary animate-pulse" />
                </span>
              ) : (
                <IconCircleArrowUp size={15} aria-hidden="true" />
              )}
            </Button>
          </Tooltip>
        </div>

        <div className="sidebar-footer-right">
          {embedded && (
            <>
              <div className="config-header-feedback">
                <Button
                  aria-describedby="codey-feedback-qr-description"
                  aria-label="问题反馈群，鼠标悬停或键盘聚焦查看二维码"
                  className="sidebar-footer-icon-btn"
                  size="icon-sm"
                  variant="ghost"
                >
                  <IconMessageCircleQuestion size={15} aria-hidden="true" />
                </Button>
                <div className="feedback-qr-popover" role="tooltip">
                  <img src={feedbackGroupQrUrl} alt="问题反馈群二维码" />
                  <span id="codey-feedback-qr-description">扫码加入问题反馈群</span>
                </div>
              </div>
              <Tooltip content="GitHub 仓库" position="top">
                <Button
                  aria-label="打开 Codey GitHub 仓库"
                  className="sidebar-footer-icon-btn"
                  onClick={() => window.open("https://github.com/SuperGness/codey", "_blank", "noopener,noreferrer")}
                  size="icon-sm"
                  variant="ghost"
                >
                  <IconBrandGithub size={15} aria-hidden="true" />
                </Button>
              </Tooltip>
            </>
          )}
          <Tooltip content="系统设置与偏好" position="top">
            <Button
              size="icon-sm"
              variant="ghost"
              className="sidebar-footer-icon-btn"
              aria-label="系统设置与偏好"
              onClick={() => setSystemSettingsOpen(true)}
            >
              <IconSettings size={15} aria-hidden="true" />
            </Button>
          </Tooltip>
        </div>
      </div>
    </>
  );

  const appContent = (
    <main className={`app-shell${embedded ? " embedded" : ""}`} onKeyDown={handleSaveShortcut}>
      <a
        className="skip-link"
        href={usageAnalysisOpen ? "#usage-analysis-title" : "#codey-settings-content"}
        onClick={(event) => {
          // 页内锚点无法跨越 ShadowRoot，直接在当前控制台内移动焦点。
          const target = event.currentTarget.closest(".app-shell")?.querySelector<HTMLElement>(
            usageAnalysisOpen ? "#usage-analysis-title" : "#codey-settings-content",
          );
          if (!target) return;
          event.preventDefault();
          target.focus();
        }}
      >
        {usageAnalysisOpen ? "跳至用量分析" : "跳至设置内容"}
      </a>

      {embedded && (
        <Button
          aria-label="关闭配置"
          className="settings-close-button"
          disabled={isBusy}
          onClick={handleCloseSettings}
          size="icon"
          variant="ghost"
        >
          <X size={16} aria-hidden="true" />
        </Button>
      )}

      {usageAnalysisOpen && (
        <>
          <UsageAnalysisHeader onBack={() => setUsageAnalysisOpen(false)} />
          <div className="page-scroll">
            <UsageAnalysisPanel />
          </div>
        </>
      )}
      <SettingsLayout
        active={!embedded || modalVisible}
        hidden={usageAnalysisOpen}
        brand={brand}
        contentRef={settingsScroll}
        contentHeader={
          <PinnedAnnouncementBanner announcement={pinnedAnnouncement} launchId={status.codeyLaunchId} />
        }
        contentFooter={saveBar}
        sidebarFooter={sidebarFooter}
        navigationRequest={navRequest}
        sections={{
          overview: (active) => (
            <>
              <SettingsPageHeader
                id="overview-title"
                title="基础功能"
                icon={<IconLayoutDashboard size={15} />}
                description="查看 Codex 运行状态，管理客户端功能与通知。"
              />
              <OperationsPanel
                active={active}
                olemStatus={olemStatus}
                status={operationsStatus}
                busy={busy}
                isBusy={isBusy}
                pluginMarketplaceStatus={pluginMarketplaceStatus}
                onRepairPluginMarketplace={handleRepairPluginMarketplace}
                configRepairNotice={configRepairNotice}
              />
              <div className="overview-config">
              <FeaturePolicyCard
                config={config}
                olemStatus={olemStatus}
                olemActive={status.running && status.olemActive === true}
                olemLocalActive={status.olemLocalActive}
                savedOlemLocal={persistedConfigRef.current?.olemLocal}
                savedOlemEnabled={persistedConfigRef.current?.olemEnabled ?? config.olemEnabled}
                isWindowsClient={status.clientPlatform === "windows"}
                active={active && overlayActive}
                popupContainer={popupContainer}
                isBusy={isBusy}
                configEditingDisabled={isBusy && busy !== "save"}
                onConfigChange={handleConfigChange}
                onToggleOlem={handleToggleOlem}
                onRemoveOlem={handleRemoveOlem}
                onUnmanageOlem={handleUnmanageOlem}
                onCheckOlemUpdate={handleCheckOlemUpdate}
                onUpdateOlem={handleUpdateOlem}
                onAddChannel={handleAddNotificationChannel}
                onChannelChange={handleNotificationChannelChange}
                onRequestRemoveChannel={handleRequestRemoveNotificationChannel}
              />
              </div>
            </>
          ),
          models: (active) => (
            <ModelSection
              active={active}
              config={config}
              retryStatusCodesDraft={retryStatusCodesDraft}
              onRetryStatusCodesDraftChange={changeRetryStatusCodesDraft}
              remoteCompaction={status.remoteCompaction}
              currentProvider={provider ?? null}
              officialAccountAvailable={status.officialAccountAvailable === true}
              popupContainer={popupContainer}
              modelState={modelState}
              dirty={dirty}
              canSyncCurrentProvider={canSyncCurrentProvider}
              isBusy={isBusy}
              busy={busy}
              showAccountUsageInHeader={config.showAccountUsageInHeader}
              subagentModelOptions={subagentModelOptions}
              onToggleLocalRouter={handleToggleLocalRouter}
              onToggleRouteRequestLog={handleToggleRouteRequestLog}
              onOpenUsageAnalysis={handleOpenUsageAnalysis}
              onSaveRoute={handleSaveRoute}
              onSetRouteEnabled={handleSetRouteEnabled}
              onReorderRoute={handleReorderRoute}
              onReorderRouteModels={handleReorderRouteModels}
              onDeleteRoute={handleDeleteRoute}
              onFetchRouteModels={handleFetchRouteModels}
              onOfficialAccountsChanged={handleOfficialAccountsChanged}
              onNotice={handleNotice}
              onSaveOfficialRouteSettings={handleSaveOfficialRouteSettings}
              onSetDefaultModel={handleSetRouteDefaultModel}
              onConfigChange={handleConfigChange}
              onRequestConfirmation={setConfirmation}
            />
          ),
          prompt: (active) => (
            <PromptOptimizationCard
              active={active}
              config={config}
              isBusy={isBusy}
              subagentModelOptions={subagentModelOptions}
              onConfigChange={handleConfigChange}
              onNotice={setNotice}
            />
          ),
          subagents: (active) => (
            <SubagentPolicyCard
              active={active}
              config={config}
              isBusy={isBusy}
              subagentModelOptions={subagentModelOptions}
              onConfigChange={handleConfigChange}
              onSubagentOptimizationChange={handleSubagentOptimizationChange}
            />
          ),
          plugins: (active) => (
            <CodeyPluginsSection active={active} container={popupContainer} />
          ),
          mcp: (active) => (
            <CodexExtensionsPage kind="mcp" active={active} request={extensionRequest} container={popupContainer} />
          ),
          skills: (active) => (
            <CodexExtensionsPage kind="skill" active={active} request={extensionRequest} container={popupContainer} />
          ),
          storageCleanup: (active) => (
            <StorageCleanupPage active={active} container={popupContainer} />
          ),
        }}
      />

      <NoticeToast controller={noticeController} />
      <ConfigApplyErrorToastHost
        active={!embedded || modalVisible}
        configApply={status.configApply}
        configApplyError={configApplyError}
        onRetry={handleRetryConfigApply}
      />

      <ModelPickerDialog
        open={modelPickerVisible}
        routeConfigReadOnly={config?.localRouterEnabled === false}
        officialOnly={officialOnly}
        isBusy={isBusy}
        busy={busy}
        container={popupContainer}
        customModelInput={customModelInput}
        modelInputError={modelInputError}
        modelSyncWarning={modelSyncWarning}
        loading={modelPickerLoading}
        autoReviewSupported={draftAutoReviewSupported}
        reasoningEffortCapabilities={modelPickerReasoningCapabilities}
        thirdPartyModelOptions={thirdPartyModelOptions}
        modelState={modelEditorState}
        draftModelSet={draftModelSet}
        draftModelContexts={draftModelContexts}
        draftReasoningEfforts={draftReasoningEfforts}
        draftModelUltrafast={draftModelUltrafast}
        onUpdateDraftModelUltrafast={updateDraftModelUltrafast}
        reasoningEffortAutoByModel={reasoningEffortAutoByModel}
        onUpdateDraftModelContext={updateDraftModelContext}
        onUpdateDraftReasoningEffort={updateDraftReasoningEffort}
        onResetDraftReasoningEffort={resetDraftReasoningEffort}
        manualThirdPartyModelKeys={draftManualThirdPartyModelKeys}
        onOpenChange={handleModelPickerOpenChange}
        onCustomModelInputChange={updateCustomModelInput}
        onAddCustomModel={addCustomModel}
        onToggleDraftModel={toggleDraftModel}
        onDeleteThirdPartyModel={deleteDraftThirdPartyModel}
        onAutoReviewSupportedChange={setDraftAutoReviewSupported}
        onSave={saveModelSelection}
      />

      <ConfirmationDialogHost
        container={popupContainer}
        controller={confirmationController}
      />

      <SystemSettingsDialog
        open={systemSettingsOpen}
        onOpenChange={setSystemSettingsOpen}
        container={popupContainer}
        appVersion={status.appVersion}
        codexAppVersion={status.codexAppVersion}
        codexAppPath={status.codexAppPath || config.codexAppPath}
        isBusy={isBusy}
        busy={busy}
        onRepairCodexConfig={handleRepairCodexConfig}
        configRepairNotice={configRepairNotice}
        codeyUpdatePolicy={config.codeyUpdatePolicy}
        onCodeyUpdatePolicyChange={handleChangeUpdatePolicy}
        onOpenStorageCleanup={handleOpenStorageCleanup}
      />
    </main>
  );
  return embedded ? (
    <SettingsModalShell
      afterClose={onAfterClose}
      container={modalContainer}
      header={null}
      onCancel={handleCloseSettings}
      visible={modalVisible}
    >
      {appContent}
    </SettingsModalShell>
  ) : (
    appContent
  );
}
