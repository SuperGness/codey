export const olemCallTypes = [
  ["explore", "检索与读取"],
  ["apply", "代码编辑"],
  ["impact", "影响分析"],
  ["verify", "项目检查"],
  ["codeMode", "代码模式"],
  ["exec", "命令执行"],
] as const;

type OlemToolCalls = Record<(typeof olemCallTypes)[number][0], number>;

export function countOlemCalls(calls: OlemToolCalls) {
  return olemCallTypes.reduce((sum, [key]) => sum + calls[key], 0);
}

export type OlemGain = {
  projectCount: number;
  eventCount: number;
  duplicateReadSavedBytes: number;
  logSavedBytes: number;
  incomplete: boolean;
  noTrustedProjects?: boolean;
  toolCalls: OlemToolCalls | null;
  toolCallError?: string;
};

export function emptyOlemGainReason(gain: OlemGain) {
  if (gain.noTrustedProjects) return "未找到已信任的本地项目。请先在 Codex 中打开并信任要统计的项目。";
  if (gain.toolCalls && countOlemCalls(gain.toolCalls) > 0) {
    return "已有 Olem 调用，尚未找到节省记录。普通检索和编辑不一定减少文本，不能按调用次数推算费用。";
  }
  return "尚未找到 Olem 收益记录。避免重复读取或折叠日志后，才能估算节省的 Token 和费用。";
}

// 与 Olem gain 的本地估算一致，两类节省的字节数分别向上取整。
export const bytesPerToken = 4;
export const usdPerMillionTokens = 3;

export function estimateOlemGain(gain: OlemGain) {
  const reads = Math.ceil(gain.duplicateReadSavedBytes / bytesPerToken);
  const logs = Math.ceil(gain.logSavedBytes / bytesPerToken);
  const total = reads + logs;
  const usd = total * usdPerMillionTokens / 1_000_000;
  const cost = usd > 0 && usd < 0.0001
    ? "< $0.0001"
    : usd.toLocaleString("en-US", { style: "currency", currency: "USD", maximumFractionDigits: 4 });
  return { reads, logs, total, cost };
}
