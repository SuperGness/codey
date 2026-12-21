export const olemCallTypes = [
  ["explore", "检索与读取"],
  ["apply", "代码编辑"],
  ["impact", "影响分析"],
  ["verify", "项目检查"],
  ["codeMode", "代码模式"],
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
  toolCalls: OlemToolCalls | null;
  toolCallError?: string;
};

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
