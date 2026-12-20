export type PinnedAnnouncement = {
  id: string;
  title: string;
  text: string;
};

export const RECOMMENDED_CODEX_VERSION = "26.1215";
const DISMISSED_ANNOUNCEMENT_STORAGE_PREFIX = "codey.dismissedAnnouncement.";

function versionParts(version: string): number[] | null {
  const match = version.trim().replace(/^v/i, "").match(/^\d+(?:\.\d+)*/);
  return match ? match[0].split(".").map(Number) : null;
}

export function isVersionBelow(version: string, minimum: string): boolean {
  const current = versionParts(version);
  const target = versionParts(minimum);
  if (!current || !target) return false;
  for (let index = 0; index < Math.max(current.length, target.length); index += 1) {
    const diff = (current[index] ?? 0) - (target[index] ?? 0);
    if (diff !== 0) return diff < 0;
  }
  return false;
}

export function pinnedAnnouncementFor(codexAppVersion?: string): PinnedAnnouncement | null {
  const version = codexAppVersion?.trim().replace(/^v/i, "");
  if (!version || !isVersionBelow(version, RECOMMENDED_CODEX_VERSION)) return null;
  return {
    id: `codex-upgrade-${RECOMMENDED_CODEX_VERSION}`,
    title: "建议升级 Codex",
    text: `当前版本 v${version} 较旧，部分功能可能异常，请升级到 v${RECOMMENDED_CODEX_VERSION} 或更高版本以获得更好的体验。`,
  };
}

export function isAnnouncementDismissed(id: string, launchId: string): boolean {
  try {
    return window.localStorage.getItem(DISMISSED_ANNOUNCEMENT_STORAGE_PREFIX + id) === launchId;
  } catch {
    return false;
  }
}

export function dismissAnnouncement(id: string, launchId: string) {
  try {
    window.localStorage.setItem(DISMISSED_ANNOUNCEMENT_STORAGE_PREFIX + id, launchId);
  } catch {}
}
