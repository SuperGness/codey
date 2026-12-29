export type CleanupGroupKind = "recommended" | "manual" | "protected";

export type CleanupCategory =
  | "updates"
  | "patchCache"
  | "sessionTransfers"
  | "startupBackups"
  | "pluginLogs"
  | "requestLogs"
  | "orphanSessionRollout"
  | "missingRolloutIndex"
  | "legacyResidue"
  | "deletedSessionData"
  | "databaseSpace"
  | "codexTempFiles"
  | "rotatedLogs"
  | "codexCache"
  | "codexRuntime"
  | "codexAppCache"
  | "protectedResource";

export interface CleanupPathDetail {
  path: string;
  sizeBytes: number;
  note?: string;
  /** 受保护条目中始终不可删除的路径。 */
  locked?: boolean;
}

export interface CleanupSubItem {
  id: string;
  title: string;
  path: string;
  count: number;
  countUnit: string;
  sizeBytes: number;
  createdAtMs?: number;
}

export interface OrphanSessionMeta {
  sessionId: string;
  project?: string;
  lastActiveMs?: number;
  filePath: string;
  archived: boolean;
  preview?: string;
}

export interface UnscannedScope {
  scope: string;
  path: string;
  reason: string;
}

export interface CleanupScanItem {
  id: string;
  group: CleanupGroupKind;
  category: CleanupCategory;
  title: string;
  sourceLabel: string;
  basis: string;
  impact: string;
  count: number;
  countUnit: string;
  sizeBytes: number;
  showSize: boolean;
  selectable: boolean;
  defaultSelected: boolean;
  paths: CleanupPathDetail[];
  pathsTruncatedCount: number;
  children?: CleanupSubItem[];
  sessionMeta?: OrphanSessionMeta;
  /** 受保护条目中有确认后可以手动删除的部分。 */
  overridable?: boolean;
  overridableBytes?: number;
}

export interface StorageOverviewEntry {
  name: string;
  path: string;
  sizeBytes: number;
  fileCount: number;
  isDir: boolean;
  description?: string;
  cleanableBytes: number;
}

export interface StorageOverviewRoot {
  id: string;
  label: string;
  path: string;
  totalBytes: number;
  cleanableBytes: number;
  entries: StorageOverviewEntry[];
  otherEntriesCount: number;
  otherEntriesBytes: number;
  incomplete: boolean;
}

export interface StorageScanReport {
  status: "ok";
  scanId: string;
  scannedAtMs: number;
  codexHome: string;
  recommended: CleanupScanItem[];
  manual: CleanupScanItem[];
  protected: CleanupScanItem[];
  unscannedScopes: UnscannedScope[];
  overview: StorageOverviewRoot[];
  cleanableTotalBytes: number;
  recommendedTotalBytes: number;
  protectedTotalBytes: number;
}

export interface StorageScanCancelled {
  status: "cancelled";
  scanId: string;
}

export type StorageScanResponse = StorageScanReport | StorageScanCancelled;

export type StorageScanProgress =
  | { status: "idle"; scanId: string }
  | { status: "running"; scanId: string; total: number; completed: number; running: string[] };

export interface ExecutionItemOutcome {
  id: string;
  category: CleanupCategory;
  title: string;
  freedBytes: number;
  affectedCount: number;
  paths: string[];
  reason?: string;
}

export interface StorageCleanupExecutionReport {
  status: "ok";
  scanId: string;
  actualFreedBytes: number;
  cleaned: ExecutionItemOutcome[];
  skipped: ExecutionItemOutcome[];
  failed: ExecutionItemOutcome[];
}

export interface PreviewSummaryItem {
  id: string;
  category: CleanupCategory;
  title: string;
  sourceLabel: string;
  impact: string;
  count: number;
  countUnit: string;
  sizeBytes: number;
  paths: CleanupPathDetail[];
  pathsTruncatedCount: number;
  isRequestLogs: boolean;
  isProtected: boolean;
}

export type StorageCleanupPhase = "idle" | "scanning" | "ready" | "confirming" | "executing";
