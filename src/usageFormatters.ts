// 时间图的悬停会反复重绘；复用格式器，避免为每个时间分组重新加载区域格式。
const utcMinuteOptions: Intl.DateTimeFormatOptions = {
  timeZone: "UTC", month: "2-digit", day: "2-digit",
  hour: "2-digit", minute: "2-digit", hour12: false,
};
const utcMinuteFormatter = new Intl.DateTimeFormat("zh-CN", { ...utcMinuteOptions, year: "numeric" });
const utcShortMinuteFormatter = new Intl.DateTimeFormat("zh-CN", utcMinuteOptions);
const utcTimeFormatter = new Intl.DateTimeFormat("zh-CN", { timeZone: "UTC", hour: "2-digit", minute: "2-digit", hour12: false });
const compactNumberFormatter = new Intl.NumberFormat("en", { notation: "compact", maximumFractionDigits: 1 });

export function formatUsageUtcMinute(timestamp: number): string {
  return utcMinuteFormatter.format(timestamp);
}

export function formatUsageShortDate(timestamp: number, includeYear: boolean): string {
  return (includeYear ? utcMinuteFormatter : utcShortMinuteFormatter).format(timestamp);
}

export function formatCompactUsageNumber(value: number | null): string {
  return value == null ? "—" : compactNumberFormatter.format(value);
}

export function formatUsageTime(timestamp: number): string {
  return utcTimeFormatter.format(timestamp);
}

export function formatUsageDuration(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms)) return "—";
  return ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(ms < 10_000 ? 2 : 1)} s`;
}

export function formatUsagePercent(value: number | null | undefined, digits = 1): string {
  return value == null || !Number.isFinite(value) ? "—" : `${value.toFixed(digits)}%`;
}
