import type {
  CleanupScanItem,
  PreviewSummaryItem,
  StorageScanReport,
} from "./types";

export interface SelectionSummary {
  payloadIds: string[];
  selectedItems: PreviewSummaryItem[];
  estimatedBytes: number;
  canPreview: boolean;
  includesRequestLogs: boolean;
  includesCodexCache: boolean;
  includesDatabaseMaintenance: boolean;
  includesProtected: boolean;
  protectedBytes: number;
}

const CODEX_CACHE_CATEGORIES = new Set(["codexCache", "codexRuntime", "codexAppCache"]);
const DATABASE_CATEGORIES = new Set(["deletedSessionData", "databaseSpace"]);

export interface StorageBreakdown {
  totalBytes: number;
  selectedBytes: number;
  unselectedCleanableBytes: number;
  protectedBytes: number;
  otherBytes: number;
}

export function initialSelectedIds(report: StorageScanReport): Set<string> {
  const next = new Set<string>();
  for (const item of [...report.recommended, ...report.manual]) {
    if (!item.selectable || !item.defaultSelected) continue;
    if (item.children && item.children.length > 0) {
      for (const child of item.children) {
        next.add(child.id);
      }
    } else {
      next.add(item.id);
    }
  }
  return next;
}

/** 可勾选：可清理条目，或带可手动删除部分的受保护条目。 */
export function isItemSelectable(item: CleanupScanItem): boolean {
  return item.selectable || item.overridable === true;
}

export function getItemCheckedState(
  item: CleanupScanItem,
  selectedIds: ReadonlySet<string>,
): boolean | "indeterminate" {
  if (!isItemSelectable(item)) return false;
  if (item.children && item.children.length > 0) {
    let selectedCount = 0;
    for (const child of item.children) {
      if (selectedIds.has(child.id)) selectedCount += 1;
    }
    if (selectedCount === 0) return false;
    if (selectedCount === item.children.length) return true;
    return "indeterminate";
  }
  return selectedIds.has(item.id);
}

export function toggleParentItem(
  item: CleanupScanItem,
  selectedIds: ReadonlySet<string>,
): Set<string> {
  const next = new Set(selectedIds);
  if (!isItemSelectable(item)) return next;
  if (item.children && item.children.length > 0) {
    const allSelected = item.children.every((child) => next.has(child.id));
    next.delete(item.id);
    for (const child of item.children) {
      if (allSelected) {
        next.delete(child.id);
      } else {
        next.add(child.id);
      }
    }
    return next;
  }
  if (next.has(item.id)) {
    next.delete(item.id);
  } else {
    next.add(item.id);
  }
  return next;
}

export function toggleSubItem(
  item: CleanupScanItem,
  childId: string,
  selectedIds: ReadonlySet<string>,
): Set<string> {
  const next = new Set(selectedIds);
  if (!item.selectable || !item.children?.some((child) => child.id === childId)) {
    return next;
  }
  next.delete(item.id);
  if (next.has(childId)) {
    next.delete(childId);
  } else {
    next.add(childId);
  }
  return next;
}

export function computeSelectionSummary(
  report: StorageScanReport | null,
  selectedIds: ReadonlySet<string>,
): SelectionSummary {
  if (!report) {
    return {
      payloadIds: [],
      selectedItems: [],
      estimatedBytes: 0,
      canPreview: false,
      includesRequestLogs: false,
      includesCodexCache: false,
      includesDatabaseMaintenance: false,
      includesProtected: false,
      protectedBytes: 0,
    };
  }

  const payloadIds: string[] = [];
  const selectedItems: PreviewSummaryItem[] = [];
  let estimatedBytes = 0;
  let includesRequestLogs = false;
  let includesCodexCache = false;
  let includesDatabaseMaintenance = false;

  for (const item of [...report.recommended, ...report.manual]) {
    if (!item.selectable) continue;
    if (item.children && item.children.length > 0) {
      const chosenChildren = item.children.filter((child) =>
        selectedIds.has(child.id) || selectedIds.has(item.id),
      );
      if (chosenChildren.length === 0) continue;
      if (CODEX_CACHE_CATEGORIES.has(item.category)) includesCodexCache = true;
      if (
        DATABASE_CATEGORIES.has(item.category) &&
        chosenChildren.some(
          (child) =>
            child.id.includes(":history:") ||
            child.id.includes(":state:") ||
            item.category === "databaseSpace",
        )
      ) {
        includesDatabaseMaintenance = true;
      }
      let subBytes = 0;
      for (const child of chosenChildren) {
        payloadIds.push(child.id);
        subBytes += child.sizeBytes;
      }
      estimatedBytes += subBytes;
      selectedItems.push({
        id: item.id,
        category: item.category,
        title: item.title,
        sourceLabel: item.sourceLabel,
        impact: item.impact,
        count: chosenChildren.length,
        countUnit: item.countUnit,
        sizeBytes: subBytes,
        paths: chosenChildren.map((child) => ({
          path: child.path,
          sizeBytes: child.sizeBytes,
          note: `${child.count} ${child.countUnit}`,
        })),
        pathsTruncatedCount: 0,
        isRequestLogs: false,
        isProtected: false,
      });
      continue;
    }

    if (!selectedIds.has(item.id)) continue;
    payloadIds.push(item.id);
    estimatedBytes += item.sizeBytes;
    if (CODEX_CACHE_CATEGORIES.has(item.category)) includesCodexCache = true;
    const isRequestLogs = item.category === "requestLogs" || item.id === "request-logs";
    if (isRequestLogs) includesRequestLogs = true;
    selectedItems.push({
      id: item.id,
      category: item.category,
      title: isRequestLogs ? "全部本地请求日志" : item.title,
      sourceLabel: item.sourceLabel,
      impact: item.impact,
      count: item.count,
      countUnit: item.countUnit,
      sizeBytes: item.sizeBytes,
      paths: item.paths,
      pathsTruncatedCount: item.pathsTruncatedCount,
      isRequestLogs,
      isProtected: false,
    });
  }

  let protectedBytes = 0;
  for (const item of report.protected) {
    if (!item.overridable || !selectedIds.has(item.id)) continue;
    const sizeBytes = item.overridableBytes ?? 0;
    payloadIds.push(item.id);
    protectedBytes += sizeBytes;
    selectedItems.push({
      id: item.id,
      category: item.category,
      title: item.title,
      sourceLabel: item.sourceLabel,
      impact: item.impact,
      count: item.paths.filter((detail) => !detail.locked).length,
      countUnit: item.countUnit,
      sizeBytes,
      paths: item.paths.filter((detail) => !detail.locked),
      pathsTruncatedCount: item.pathsTruncatedCount,
      isRequestLogs: false,
      isProtected: true,
    });
  }

  return {
    payloadIds,
    selectedItems,
    estimatedBytes: estimatedBytes + protectedBytes,
    canPreview: selectedItems.length > 0,
    includesRequestLogs,
    includesCodexCache,
    includesDatabaseMaintenance,
    includesProtected: protectedBytes > 0 || selectedItems.some((item) => item.isProtected),
    protectedBytes,
  };
}

function selectionIdsOf(item: CleanupScanItem): string[] {
  if (!item.selectable) return [];
  return item.children && item.children.length > 0
    ? item.children.map((child) => child.id)
    : [item.id];
}

/** 一组条目全部已选时返回 true，用于分组的全选/取消全选。 */
export function isGroupFullySelected(
  items: CleanupScanItem[],
  selectedIds: ReadonlySet<string>,
): boolean {
  const ids = items.flatMap(selectionIdsOf);
  return ids.length > 0 && ids.every((id) => selectedIds.has(id));
}

export function setGroupSelection(
  items: CleanupScanItem[],
  selectedIds: ReadonlySet<string>,
  selected: boolean,
): Set<string> {
  const next = new Set(selectedIds);
  for (const item of items) {
    next.delete(item.id);
    for (const id of selectionIdsOf(item)) {
      if (selected) next.add(id);
      else next.delete(id);
    }
  }
  return next;
}

/** 受管目录总占用拆分为已选、可清理未选、受保护与其余数据，各段之和等于总占用。 */
export function computeStorageBreakdown(
  report: StorageScanReport | null,
  selection: Pick<SelectionSummary, "estimatedBytes" | "protectedBytes">,
): StorageBreakdown {
  if (!report) {
    return { totalBytes: 0, selectedBytes: 0, unselectedCleanableBytes: 0, protectedBytes: 0, otherBytes: 0 };
  }
  const overviewTotal = report.overview.reduce((sum, root) => sum + root.totalBytes, 0);
  const cleanable = report.cleanableTotalBytes;
  const totalBytes = Math.max(overviewTotal, cleanable + report.protectedTotalBytes);
  const protectedTotal = Math.min(report.protectedTotalBytes, totalBytes - cleanable);
  const selectedProtected = Math.min(selection.protectedBytes, protectedTotal);
  const selectedCleanable = Math.min(selection.estimatedBytes - selection.protectedBytes, cleanable);
  return {
    totalBytes,
    selectedBytes: selectedCleanable + selectedProtected,
    unselectedCleanableBytes: cleanable - selectedCleanable,
    protectedBytes: protectedTotal - selectedProtected,
    otherBytes: Math.max(0, totalBytes - cleanable - protectedTotal),
  };
}

function selectableIdsWithDefaults(report: StorageScanReport): Map<string, boolean> {
  const ids = new Map<string, boolean>();
  for (const item of [...report.recommended, ...report.manual]) {
    if (!item.selectable) continue;
    for (const id of selectionIdsOf(item)) ids.set(id, item.defaultSelected);
  }
  return ids;
}

/** 重新扫描后沿用用户对仍然存在条目的选择，新出现的条目按默认勾选。 */
export function reconcileSelection(
  previousReport: StorageScanReport | null,
  previousSelected: ReadonlySet<string>,
  nextReport: StorageScanReport,
): Set<string> {
  if (!previousReport) return initialSelectedIds(nextReport);
  const previousIds = selectableIdsWithDefaults(previousReport);
  const next = new Set<string>();
  for (const [id, defaultSelected] of selectableIdsWithDefaults(nextReport)) {
    const keep = previousIds.has(id) ? previousSelected.has(id) : defaultSelected;
    if (keep) next.add(id);
  }
  return next;
}
