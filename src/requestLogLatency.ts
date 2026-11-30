export const FIRST_CONTENT_LIMITS_MS = { warning: 10_000, critical: 60_000 };
export const TOTAL_DURATION_LIMITS_MS = { warning: 60_000, critical: 300_000 };

export function latencyTone(
  milliseconds: number | null | undefined,
  limits = FIRST_CONTENT_LIMITS_MS,
) {
  if (milliseconds == null || !Number.isFinite(milliseconds) || milliseconds < 0) return "subtle";
  if (milliseconds >= limits.critical) return "red";
  return milliseconds >= limits.warning ? "amber" : "green";
}
