import type {
  OlemStatus,
  InjectionScriptStatus,
  RuntimeStatus,
} from "./App.types";

type OptimizationFeatureIcon =
  | "code"
  | "olem"
  | "notifications"
  | "subagent";

export type EnabledOptimizationFeature = {
  id: string;
  icon: OptimizationFeatureIcon;
  name: string;
  detail?: string;
  sourceLabel: string;
};

type OptimizationRuntimeStatus = Pick<
  RuntimeStatus,
  | "running"
  | "injectionScripts"
  | "olemActive"
  | "olemLocalActive"
  | "subagentOptimizationActive"
  | "notificationChannelsActive"
  | "activeNotificationChannelCount"
>;

type InjectionStatusSummary = {
  failedInjectionScriptCount: number;
  internalInjectionError: boolean;
  internalInjectionPending: boolean;
  unverifiedInjectionScriptCount: number;
};

export function olemSettingDetails(status: OlemStatus, enabled: boolean, active: boolean) {
  let blockedReason = "";
  const scope = status.projectName ? `项目 ${status.projectName} ` : "Codex ";
  if (status.detectionFailed) {
    blockedReason = `无法读取 ${scope}配置，Olem 暂不可用`;
  } else if (status.userConfigured) {
    blockedReason = status.serverId
      ? `${scope}已配置服务 ${status.serverId}，Codey 不会重复加载 Olem`
      : `${scope}已配置 Olem 会话钩子，Codey 不会重复加载 Olem`;
  } else if (status.unsupported) {
    blockedReason = "当前系统或架构暂不支持 Olem 文件工具";
  }

  let description = blockedReason;
  if (active && !enabled) {
    description = "当前仍在使用 Olem，下次启动 Codex 时关闭";
  } else if (active) {
    description = blockedReason ? `本次已加载。下次启动时，${blockedReason}` : "本次已加载，可检索和编辑代码、分析影响并运行检查";
  } else if (!blockedReason) {
    description = !status.available
      ? enabled ? "Olem 尚未安装，安装后重启 Codex 生效" : "启用时将下载并安装最新兼容版本，重启 Codex 后生效"
      : enabled ? "下次启动 Codex 时加载 Olem" : "可检索和编辑本地代码、分析改动影响并运行项目检查";
  }
  return { blockedReason, description };
}

export function olemDiagnostic(
  status: Pick<RuntimeStatus, "running" | "olemActive" | "olemStartupError">,
  config: OlemStatus,
) {
  if (!status.running || status.olemActive) return null;
  if (status.olemStartupError) {
    return { warning: true, text: `本次启动时 Codey 未加载 Olem。${status.olemStartupError}` };
  }
  if (config.externalOlem && !config.detectionFailed) {
    const scope = config.projectName ? `项目 ${config.projectName}` : "Codex";
    return { warning: false, text: `${scope} 有外部 Olem 配置，Codey 无法确认是否生效。` };
  }
  return null;
}

export function buildEnabledOptimizationFeatures(
  status: OptimizationRuntimeStatus,
): EnabledOptimizationFeature[] {
  const injectedFeatures = (status.injectionScripts ?? [])
    .filter(
      (script) =>
        script.visibility === "feature" && script.status === "effective",
    )
    .map((script) => ({
      id: script.id,
      icon: "code" as const,
      name: script.name,
      detail: script.detail,
      sourceLabel: script.source === "user" ? "用户脚本" : "内置",
    }));
  const appliedFeatures: EnabledOptimizationFeature[] = [...injectedFeatures];

  if (status.subagentOptimizationActive === true) {
    appliedFeatures.push({
      id: "subagent-optimization",
      icon: "subagent",
      name: "子代理优化",
      detail: "子代理优化已随当前运行实例加载",
      sourceLabel: "Codey",
    });
  }

  const activeNotificationChannelCount =
    status.activeNotificationChannelCount ?? 0;
  if (
    status.notificationChannelsActive === true &&
    activeNotificationChannelCount > 0
  ) {
    appliedFeatures.push({
      id: "notification-channels",
      icon: "notifications",
      name: "消息通知",
      detail: `已启用 ${activeNotificationChannelCount} 个通知渠道`,
      sourceLabel: "Codey",
    });
  }

  if (!status.running || !status.olemActive) return appliedFeatures;

  return [
    {
      id: "olem-file-tools",
      icon: "olem",
      name: "Olem 文件工具",
      detail: status.olemLocalActive ? `本次已加载本地 Olem v${status.olemLocalActive.version}` : "Codey 已加载独立安装的 Olem",
      sourceLabel: status.olemLocalActive ? "本地" : "Codey",
    },
    ...appliedFeatures,
  ];
}

export function summarizeInjectionScripts(
  injectionScripts: readonly InjectionScriptStatus[],
): InjectionStatusSummary {
  let failedInjectionScriptCount = 0;
  let internalInjectionError = false;
  let internalInjectionPending = false;
  let unverifiedInjectionScriptCount = 0;

  for (const script of injectionScripts) {
    const failedOrUnknown =
      script.status === "failed" || script.status === "unknown";
    if (script.visibility === "internal") {
      internalInjectionPending ||= script.status === "executed";
      internalInjectionError ||= failedOrUnknown;
    } else if (script.status === "executed") {
      unverifiedInjectionScriptCount += 1;
    } else if (failedOrUnknown) {
      failedInjectionScriptCount += 1;
    }
  }

  return {
    failedInjectionScriptCount,
    internalInjectionError,
    internalInjectionPending,
    unverifiedInjectionScriptCount,
  };
}
