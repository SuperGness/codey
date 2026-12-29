import { Fragment, memo, useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { Tabs } from "@heroui/react";
import {
  IconAlertTriangle,
  IconCheck,
  IconChevronRight,
  IconCircleCheck,
  IconCopy,
  IconDatabaseExport,
  IconFolderOpen,
  IconInfoCircle,
  IconLoader2,
  IconLock,
  IconRefresh,
  IconTrash,
  IconX,
} from "@tabler/icons-react";
import {
  Button,
  Checkbox,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Tooltip,
} from "../../components/ui";
import { formatBytes, formatTimestamp } from "../../formatters";
import { SettingsPageHeader } from "../../SettingsPageHeader";
import {
  computeStorageBreakdown,
  getItemCheckedState,
  isGroupFullySelected,
  type SelectionSummary,
  type StorageBreakdown,
} from "./state";
import type {
  CleanupPathDetail,
  CleanupScanItem,
  ExecutionItemOutcome,
  StorageCleanupExecutionReport,
  StorageOverviewRoot,
  StorageScanReport,
} from "./types";
import {
  useStorageCleanupController,
  type RunningScanProgress,
  type StorageCleanupController,
} from "./useStorageCleanupController";

type TabKey = "cleanup" | "protected" | "overview";

const timeFormatter = new Intl.DateTimeFormat("zh-CN", {
  hour: "2-digit",
  minute: "2-digit",
  hour12: false,
});

/** 空目录与链接几乎不占空间，显示为不足 1 KB，避免看起来像没有内容。 */
function formatItemSize(bytes: number): string {
  return bytes > 0 ? formatBytes(bytes) : "< 1 KB";
}

function formatScanTime(ms: number): string {
  const date = new Date(ms);
  return date.toDateString() === new Date().toDateString()
    ? `今天 ${timeFormatter.format(date)}`
    : formatTimestamp(ms);
}

function RevealButton({ path, onReveal, label = "在文件管理器中显示" }: {
  path: string;
  onReveal: (path: string) => void;
  label?: string;
}) {
  return (
    <Tooltip content={label}>
      <Button variant="ghost" size="icon-sm" aria-label={`${label}：${path}`} onClick={() => onReveal(path)}>
        <IconFolderOpen size={14} aria-hidden="true" />
      </Button>
    </Tooltip>
  );
}

const HOME_DIR_PATTERN = /(?:\/Users\/(?!Shared(?:\/|$))[^/\\\s（）()]+|\/home\/[^/\\\s（）()]+|[A-Za-z]:\\Users\\[^\\/（）()]+)(?=[\\/（）()]|$)/g;

function shortenHome(text: string) {
  return text.replace(HOME_DIR_PATTERN, "~");
}

function sourceRootOf(sourceLabel: string) {
  const root = /（([^（）]+)）/.exec(sourceLabel)?.[1];
  return root && /^(~|\/|[A-Za-z]:\\)/.test(root) ? shortenHome(root) : undefined;
}

function BreakablePath({ text }: { text: string }) {
  const segments = text.match(/[^\\/]*[\\/]?/g)?.filter(Boolean) ?? [text];
  return segments.map((segment, index) => <Fragment key={index}>{index > 0 && <wbr />}{segment}</Fragment>);
}

function PathText({ path, root }: { path: string; root?: string }) {
  const display = shortenHome(path);
  const prefix = root && display.length > root.length && display.startsWith(root) && /[\\/]/.test(display[root.length]) ? root : "";
  return (
    <code className={`storage-path${prefix ? " has-root" : ""}`} title={path}>
      {prefix && <span className="storage-path-root"><BreakablePath text={prefix} /></span>}
      <BreakablePath text={display.slice(prefix.length)} />
    </code>
  );
}

function RowDetail({ id, open, children }: { id: string; open: boolean; children: ReactNode }) {
  const ref = useRef<HTMLDivElement>(null);
  const [mounted, setMounted] = useState(open);
  const [shown, setShown] = useState(open);
  useEffect(() => {
    if (open) setMounted(true);
    else setShown(false);
  }, [open]);
  useLayoutEffect(() => {
    if (!mounted || !open) return;
    void ref.current?.offsetHeight;
    setShown(true);
  }, [mounted, open]);
  if (!mounted) return null;
  return (
    <div ref={ref} id={id} className={`storage-row-collapse${shown ? " is-open" : ""}`} inert={!open}>
      <div className="storage-row-collapse-inner">
        <div className="storage-row-detail">{children}</div>
      </div>
    </div>
  );
}

function isInteractiveTarget(event: MouseEvent) {
  return event.target instanceof Element && event.target.closest("label, button, a, input") !== null;
}

function hasTextSelection() {
  const selection = window.getSelection();
  return selection !== null && !selection.isCollapsed;
}

function CopyPathButton({ path }: { path: string }) {
  const [copied, setCopied] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => {
    if (timer.current) clearTimeout(timer.current);
  }, []);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(path);
      setCopied(true);
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(() => setCopied(false), 1600);
    } catch {
      // 剪贴板不可用时保持原状
    }
  };
  return (
    <Tooltip content={copied ? "已复制" : "复制路径"}>
      <Button variant="ghost" size="icon-sm" aria-label={`复制路径：${path}`} onClick={() => void copy()}>
        {copied ? <IconCheck size={14} className="text-success" aria-hidden="true" /> : <IconCopy size={14} aria-hidden="true" />}
      </Button>
    </Tooltip>
  );
}

/* ---------------------------------------------------------------- 概要 */

const METER_SEGMENTS: Array<{ key: keyof Omit<StorageBreakdown, "totalBytes">; label: string; tone: string }> = [
  { key: "selectedBytes", label: "已选择", tone: "selected" },
  { key: "unselectedCleanableBytes", label: "还可清理", tone: "cleanable" },
  { key: "protectedBytes", label: "受保护", tone: "protected" },
  { key: "otherBytes", label: "其他数据", tone: "other" },
];

function ScanProgressLine({ progress, onCancel }: { progress: RunningScanProgress | null; onCancel: () => void }) {
  const total = progress?.total ?? 0;
  const completed = progress?.completed ?? 0;
  const ratio = total > 0 ? completed / total : 0;
  const running = progress?.running.join("、");
  return (
    <div className="storage-scan-status" role="status" aria-live="polite">
      <div className="storage-scan-status-text">
        <IconLoader2 size={14} className="animate-spin text-[var(--codey-blue)]" aria-hidden="true" />
        <span>
          {total > 0 ? `正在扫描 ${completed}/${total}` : "正在准备扫描"}
          {running ? <span className="text-[var(--codey-muted)]"> · {running}</span> : null}
        </span>
        <Button variant="ghost" size="xs" className="ml-auto" onClick={onCancel}>
          取消
        </Button>
      </div>
      <div
        className="storage-scan-track"
        role="progressbar"
        aria-label="扫描进度"
        aria-valuemin={0}
        aria-valuemax={total || 1}
        aria-valuenow={completed}
      >
        <span style={{ transform: `scaleX(${Math.max(ratio, 0.04)})` }} />
      </div>
    </div>
  );
}

function StorageSummary({
  report,
  breakdown,
  scanning,
  progress,
  onCancel,
}: {
  report: StorageScanReport | null;
  breakdown: StorageBreakdown;
  scanning: boolean;
  progress: RunningScanProgress | null;
  onCancel: () => void;
}) {
  const headingId = useId();
  const cleanable = breakdown.selectedBytes + breakdown.unselectedCleanableBytes;
  const ariaLabel = METER_SEGMENTS.map((segment) => `${segment.label} ${formatBytes(breakdown[segment.key])}`).join("，");

  return (
    <section className={`storage-summary${scanning && report ? " is-stale" : ""}`} aria-labelledby={headingId}>
      <div className="storage-summary-head">
        <h3 id={headingId} className="storage-summary-title">
          {report ? (
            <>
              受管目录共占用 <span className="tabular-nums">{formatBytes(breakdown.totalBytes)}</span>
            </>
          ) : (
            "正在统计受管目录占用"
          )}
        </h3>
        {report && (
          <p className="storage-summary-sub">
            可释放 <strong className="tabular-nums">{formatBytes(cleanable)}</strong>
            <span aria-hidden="true"> · </span>
            扫描于 {formatScanTime(report.scannedAtMs)}
          </p>
        )}
      </div>

      <div
        className={`storage-meter${report ? "" : " is-loading"}`}
        role="img"
        aria-label={report ? ariaLabel : "正在统计"}
      >
        {report &&
          breakdown.totalBytes > 0 &&
          METER_SEGMENTS.map((segment) => {
            const value = breakdown[segment.key];
            if (value <= 0) return null;
            return (
              <span
                key={segment.key}
                className={`storage-meter-segment tone-${segment.tone}`}
                style={{ flexGrow: value, minWidth: 3 }}
              />
            );
          })}
      </div>

      {report && (
        <ul className="storage-legend">
          {METER_SEGMENTS.map((segment) => (
            <li key={segment.key}>
              <span className={`storage-legend-dot tone-${segment.tone}`} aria-hidden="true" />
              <span className="storage-legend-label">{segment.label}</span>
              <span className="storage-legend-value tabular-nums">{formatBytes(breakdown[segment.key])}</span>
            </li>
          ))}
        </ul>
      )}

      {scanning && <ScanProgressLine progress={progress} onCancel={onCancel} />}
    </section>
  );
}

/* ---------------------------------------------------------------- 提示 */

function Callout({
  tone,
  icon,
  title,
  children,
  action,
  onDismiss,
}: {
  tone: "danger" | "warning" | "success" | "neutral";
  icon: ReactNode;
  title: ReactNode;
  children?: ReactNode;
  action?: ReactNode;
  onDismiss?: () => void;
}) {
  return (
    <div className={`storage-callout tone-${tone}`} role={tone === "danger" ? "alert" : "status"}>
      <span className="storage-callout-icon" aria-hidden="true">{icon}</span>
      <div className="storage-callout-body">
        <div className="storage-callout-title">{title}</div>
        {children}
      </div>
      {action}
      {onDismiss && (
        <Button variant="ghost" size="icon-sm" aria-label="关闭提示" onClick={onDismiss}>
          <IconX size={14} aria-hidden="true" />
        </Button>
      )}
    </div>
  );
}

function OutcomeList({ items, tone }: { items: ExecutionItemOutcome[]; tone: "warning" | "danger" }) {
  return (
    <ul className="storage-outcome-list">
      {items.map((item) => (
        <li key={item.id}>
          <span className={`storage-outcome-tag tone-${tone}`}>{tone === "danger" ? "失败" : "已跳过"}</span>
          <span className="min-w-0">
            <span className="font-medium text-[var(--codey-text)]">{item.title}</span>
            {item.reason && <span className="block text-[var(--codey-muted)]">{item.reason}</span>}
          </span>
        </li>
      ))}
    </ul>
  );
}

function ExecutionResult({ execution, onDismiss }: { execution: StorageCleanupExecutionReport; onDismiss: () => void }) {
  const [open, setOpen] = useState(false);
  const issues = execution.skipped.length + execution.failed.length;
  const hasFailure = execution.failed.length > 0;
  return (
    <Callout
      tone={hasFailure ? "warning" : "success"}
      icon={hasFailure ? <IconAlertTriangle size={16} /> : <IconCircleCheck size={16} />}
      title={
        <>
          已释放 <span className="tabular-nums">{formatBytes(execution.actualFreedBytes)}</span>
          {execution.cleaned.length > 0 && <span className="font-normal text-[var(--codey-muted)]"> · 清理 {execution.cleaned.length} 项</span>}
        </>
      }
      onDismiss={onDismiss}
    >
      {issues > 0 && (
        <>
          <button type="button" className="storage-link" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
            {execution.skipped.length > 0 && `${execution.skipped.length} 项已跳过`}
            {execution.skipped.length > 0 && hasFailure && "，"}
            {hasFailure && `${execution.failed.length} 项失败`}
            ，{open ? "收起原因" : "查看原因"}
          </button>
          {open && (
            <>
              <OutcomeList items={execution.failed} tone="danger" />
              <OutcomeList items={execution.skipped} tone="warning" />
            </>
          )}
        </>
      )}
    </Callout>
  );
}

/* ---------------------------------------------------------------- 条目 */

function PathList({ paths, truncated, onReveal, showSize, root }: {
  paths: CleanupPathDetail[];
  truncated: number;
  onReveal: (path: string) => void;
  showSize: boolean;
  root?: string;
}) {
  if (paths.length === 0) return null;
  return (
    <div className="storage-detail-block">
      <div className="storage-detail-label">涉及路径</div>
      <ul className="storage-path-list">
        {paths.map((detail) => (
          <li key={detail.path}>
            <div className="min-w-0 flex-1">
              <PathText path={detail.path} root={root} />
              {detail.note && <span className="storage-path-note">{detail.note}</span>}
            </div>
            {detail.locked && (
              <span className="storage-lock-tag">
                <IconLock size={11} aria-hidden="true" />
                不可删除
              </span>
            )}
            {showSize && detail.sizeBytes > 0 && (
              <span className="storage-path-size tabular-nums">{formatBytes(detail.sizeBytes)}</span>
            )}
            <RevealButton path={detail.path} onReveal={onReveal} />
          </li>
        ))}
      </ul>
      {truncated > 0 && <p className="storage-detail-hint">另有 {truncated} 个路径未列出，清理时一并复核处理。</p>}
    </div>
  );
}

function ItemFacts({ item }: { item: CleanupScanItem }) {
  return (
    <dl className="storage-facts">
      <div>
        <dt>{item.selectable ? "判断依据" : "保护原因"}</dt>
        <dd>{item.basis}</dd>
      </div>
      <div>
        <dt>{item.selectable ? "删除影响" : "处理方式"}</dt>
        <dd>{item.impact}</dd>
      </div>
      <div>
        <dt>来源</dt>
        <dd className="break-all" title={item.sourceLabel}>{shortenHome(item.sourceLabel)}</dd>
      </div>
    </dl>
  );
}

function SessionFacts({ item }: { item: CleanupScanItem }) {
  const meta = item.sessionMeta;
  if (!meta) return null;
  return (
    <dl className="storage-facts">
      {meta.preview && (
        <div>
          <dt>第一条消息</dt>
          <dd>{meta.preview}</dd>
        </div>
      )}
      <div>
        <dt>所属项目</dt>
        <dd className="break-all">{meta.project || "未记录项目路径"}</dd>
      </div>
      <div>
        <dt>最后活动</dt>
        <dd>{meta.lastActiveMs ? formatTimestamp(meta.lastActiveMs) : "未知"} · {meta.archived ? "归档会话" : "普通会话"}</dd>
      </div>
    </dl>
  );
}

function RowSummary({ item, expanded, onToggle, controlsId, selectedBytes, partialLabel = "已选" }: {
  item: CleanupScanItem;
  expanded: boolean;
  onToggle: () => void;
  controlsId: string;
  selectedBytes?: number;
  partialLabel?: string;
}) {
  const countText = `${item.count} ${item.countUnit}`;
  return (
    <button
      type="button"
      className="storage-row-toggle"
      aria-expanded={expanded}
      aria-controls={controlsId}
      onClick={onToggle}
    >
      <span className="storage-row-text">
        <span className="storage-row-title">
          <span className="truncate">{item.title}</span>
          <span className="storage-row-count">{countText}</span>
        </span>
        <span className="storage-row-meta">{item.selectable ? item.impact : item.basis}</span>
      </span>
      <span className="storage-row-size tabular-nums">
        {item.showSize ? formatItemSize(item.sizeBytes) : "不计空间"}
        {selectedBytes !== undefined && (
          <span className="storage-row-partial">{partialLabel} {formatItemSize(selectedBytes)}</span>
        )}
      </span>
      <IconChevronRight size={15} className="storage-row-chevron" aria-hidden="true" />
    </button>
  );
}

function CleanupItemRow({ item, selectedIds, disabled, onToggle, onToggleChild, onReveal }: {
  item: CleanupScanItem;
  selectedIds: ReadonlySet<string>;
  disabled: boolean;
  onToggle: (item: CleanupScanItem) => void;
  onToggleChild: (item: CleanupScanItem, childId: string) => void;
  onReveal: (path: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const detailId = useId();
  const checked = getItemCheckedState(item, selectedIds);
  const children = item.children ?? [];
  const selectedChildren = children.filter((child) => selectedIds.has(child.id));
  const selectedChildBytes = selectedChildren.reduce((sum, child) => sum + child.sizeBytes, 0);
  const partialBytes = checked === "indeterminate" ? selectedChildBytes : undefined;
  const sourceRoot = sourceRootOf(item.sourceLabel);

  return (
    <li className={`storage-row${checked ? " is-selected" : ""}${expanded ? " is-expanded" : ""}`}>
      <div className="storage-row-main">
        <span className="storage-row-lead">
          <Checkbox
            aria-label={`选择${item.title}`}
            checked={checked}
            disabled={disabled}
            onCheckedChange={() => onToggle(item)}
          />
        </span>
        <RowSummary
          item={item}
          expanded={expanded}
          onToggle={() => setExpanded((value) => !value)}
          controlsId={detailId}
          selectedBytes={partialBytes}
        />
      </div>
      <RowDetail id={detailId} open={expanded}>
        <ItemFacts item={item} />
        {children.length > 0 ? (
          <div className="storage-detail-block">
            <div className="storage-detail-head">
              <span className="storage-detail-label">包含内容</span>
              <span className={`storage-detail-stat tabular-nums${selectedChildren.length > 0 ? " is-active" : ""}`}>
                已选 {selectedChildren.length}/{children.length}
                {selectedChildren.length > 0 && ` · ${formatItemSize(selectedChildBytes)}`}
              </span>
            </div>
            <ul className="storage-child-list">
              {children.map((child) => {
                const childChecked = selectedIds.has(child.id);
                return (
                  <li
                    key={child.id}
                    className={`${childChecked ? "is-selected" : ""}${disabled ? " is-disabled" : ""}`}
                    onClick={(event) => {
                      if (disabled || isInteractiveTarget(event) || hasTextSelection()) return;
                      onToggleChild(item, child.id);
                    }}
                  >
                    <Checkbox
                      aria-label={`选择${child.title}`}
                      checked={childChecked}
                      disabled={disabled}
                      onCheckedChange={() => onToggleChild(item, child.id)}
                    />
                    <div className="min-w-0 flex-1">
                      <div className="storage-child-title">
                        {child.title}
                        <span className="storage-row-count">
                          {child.count} {child.countUnit}
                          {child.createdAtMs ? ` · ${formatTimestamp(child.createdAtMs)}` : ""}
                        </span>
                      </div>
                      <PathText path={child.path} root={sourceRoot} />
                    </div>
                    <span className="storage-path-size tabular-nums">{formatItemSize(child.sizeBytes)}</span>
                    <RevealButton path={child.path} onReveal={onReveal} />
                  </li>
                );
              })}
            </ul>
          </div>
        ) : (
          <PathList paths={item.paths} truncated={item.pathsTruncatedCount} onReveal={onReveal} showSize={item.showSize} root={sourceRoot} />
        )}
      </RowDetail>
    </li>
  );
}

function ProtectedItemRow({ item, selectedIds, disabled, onToggle, onReveal }: {
  item: CleanupScanItem;
  selectedIds: ReadonlySet<string>;
  disabled: boolean;
  onToggle: (item: CleanupScanItem) => void;
  onReveal: (path: string) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const detailId = useId();
  const checked = item.overridable === true && selectedIds.has(item.id);
  const partial = item.overridable && (item.overridableBytes ?? 0) < item.sizeBytes ? item.overridableBytes ?? 0 : undefined;
  return (
    <li className={`storage-row${checked ? " is-selected is-forced" : ""}${expanded ? " is-expanded" : ""}`}>
      <div className="storage-row-main">
        {item.overridable ? (
          <span className="storage-row-lead">
            <Checkbox
              aria-label={`手动删除${item.title}`}
              checked={checked}
              disabled={disabled}
              onCheckedChange={() => onToggle(item)}
            />
          </span>
        ) : (
          <Tooltip content="正在使用或被引用，不能删除">
            <span className="storage-row-lead storage-row-lock" aria-label="不能删除">
              <IconLock size={14} aria-hidden="true" />
            </span>
          </Tooltip>
        )}
        <RowSummary
          item={item}
          expanded={expanded}
          onToggle={() => setExpanded((value) => !value)}
          controlsId={detailId}
          selectedBytes={partial}
          partialLabel="可删除"
        />
      </div>
      <RowDetail id={detailId} open={expanded}>
        <ItemFacts item={item} />
        <SessionFacts item={item} />
        <PathList paths={item.paths} truncated={item.pathsTruncatedCount} onReveal={onReveal} showSize={item.showSize} root={sourceRootOf(item.sourceLabel)} />
      </RowDetail>
    </li>
  );
}

function CleanupGroup({ title, hint, items, controller, disabled }: {
  title: string;
  hint: string;
  items: CleanupScanItem[];
  controller: StorageCleanupController;
  disabled: boolean;
}) {
  if (items.length === 0) return null;
  const total = items.reduce((sum, item) => sum + item.sizeBytes, 0);
  const allSelected = isGroupFullySelected(items, controller.selectedIds);
  return (
    <div className="storage-group">
      <div className="storage-group-head">
        <div className="min-w-0">
          <h4 className="storage-group-title">
            {title}
            <span className="storage-group-total tabular-nums">{formatBytes(total)}</span>
          </h4>
          <p className="storage-group-hint">{hint}</p>
        </div>
        <Button variant="ghost" size="xs" disabled={disabled} onClick={() => controller.toggleGroup(items)}>
          {allSelected ? "取消全选" : "全选"}
        </Button>
      </div>
      <ul className="storage-list">
        {items.map((item) => (
          <CleanupItemRow
            key={item.id}
            item={item}
            selectedIds={controller.selectedIds}
            disabled={disabled}
            onToggle={controller.toggleItem}
            onToggleChild={controller.toggleSubItem}
            onReveal={(path) => void controller.revealPath(path)}
          />
        ))}
      </ul>
    </div>
  );
}

function EmptyState({ icon, title, children }: { icon: ReactNode; title: string; children?: ReactNode }) {
  return (
    <div className="storage-empty">
      <span className="storage-empty-icon" aria-hidden="true">{icon}</span>
      <div className="storage-empty-title">{title}</div>
      {children && <p className="storage-empty-text">{children}</p>}
    </div>
  );
}

function ListSkeleton() {
  return (
    <ul className="storage-list" aria-hidden="true">
      {[72, 54, 64, 46].map((width) => (
        <li key={width} className="storage-row storage-skeleton-row">
          <span className="storage-skeleton-box size-[18px]" />
          <span className="flex min-w-0 flex-1 flex-col gap-1.5">
            <span className="storage-skeleton-box h-3" style={{ width: `${width}%` }} />
            <span className="storage-skeleton-box h-2.5" style={{ width: `${width - 20}%` }} />
          </span>
          <span className="storage-skeleton-box h-3 w-12" />
        </li>
      ))}
    </ul>
  );
}

/* ---------------------------------------------------------------- 空间占用 */

function OverviewRoot({ root, onReveal }: { root: StorageOverviewRoot; onReveal: (path: string) => void }) {
  const largest = root.entries[0]?.sizeBytes ?? 0;
  return (
    <div className="storage-overview-root">
      <div className="storage-overview-head">
        <div className="min-w-0 flex-1">
          <h4 className="storage-group-title">
            {root.label}
            <span className="storage-group-total tabular-nums">{formatBytes(root.totalBytes)}</span>
            {root.cleanableBytes > 0 && (
              <span className="storage-chip tabular-nums">可释放 {formatBytes(root.cleanableBytes)}</span>
            )}
          </h4>
          <code className="storage-path">{root.path}</code>
        </div>
        <CopyPathButton path={root.path} />
        <RevealButton path={root.path} onReveal={onReveal} label="打开目录" />
      </div>
      <ul className="storage-list storage-overview-list">
        {root.entries.map((entry) => {
          const width = largest > 0 ? (entry.sizeBytes / largest) * 100 : 0;
          const cleanableWidth = entry.sizeBytes > 0 ? (entry.cleanableBytes / entry.sizeBytes) * 100 : 0;
          return (
            <li key={entry.path} className="storage-overview-entry">
              <div className="min-w-0 flex-1">
                <div className="storage-overview-name">
                  <code className="truncate">{entry.name}</code>
                  {entry.description && <span className="storage-overview-desc">{entry.description}</span>}
                </div>
                <div className="storage-overview-bar" aria-hidden="true">
                  <span style={{ width: `${Math.max(width, entry.sizeBytes > 0 ? 1 : 0)}%` }}>
                    {cleanableWidth > 0 && <span style={{ width: `${cleanableWidth}%` }} />}
                  </span>
                </div>
              </div>
              <span className="storage-overview-size tabular-nums">
                {formatBytes(entry.sizeBytes)}
                {entry.cleanableBytes > 0 && (
                  <span className="storage-row-partial">可释放 {formatBytes(entry.cleanableBytes)}</span>
                )}
              </span>
              <RevealButton path={entry.path} onReveal={onReveal} />
            </li>
          );
        })}
        {root.otherEntriesCount > 0 && (
          <li className="storage-overview-entry storage-overview-other">
            <span className="flex-1">其余 {root.otherEntriesCount} 项</span>
            <span className="storage-overview-size tabular-nums">{formatBytes(root.otherEntriesBytes)}</span>
          </li>
        )}
      </ul>
      {root.incomplete && <p className="storage-detail-hint">部分子目录无法读取，实际占用可能更大。</p>}
    </div>
  );
}

/* ---------------------------------------------------------------- 选择栏与确认 */

function SelectionBar({ selection, disabled, onReset, onClear, onConfirm }: {
  selection: SelectionSummary;
  disabled: boolean;
  onReset: () => void;
  onClear: () => void;
  onConfirm: () => void;
}) {
  const count = selection.selectedItems.length;
  return (
    <div className="storage-selection-bar" role="region" aria-label="清理所选内容">
      <span className="storage-selection-text">
        {count > 0 ? (
          <>
            已选 {count} 项 · <strong className="tabular-nums">{formatBytes(selection.estimatedBytes)}</strong>
          </>
        ) : (
          "未选择内容"
        )}
      </span>
      <Button variant="ghost" size="sm" disabled={disabled} onClick={onReset}>
        恢复建议
      </Button>
      {count > 0 && (
        <Button variant="ghost" size="sm" disabled={disabled} onClick={onClear}>
          清空
        </Button>
      )}
      <Button variant="destructive" size="sm" disabled={disabled || !selection.canPreview} onClick={onConfirm}>
        <IconTrash size={14} aria-hidden="true" />
        <span>清理</span>
      </Button>
    </div>
  );
}

function ConfirmDialog({ open, busy, selection, container, onCancel, onConfirm }: {
  open: boolean;
  busy: boolean;
  selection: SelectionSummary;
  container?: HTMLElement | null;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  const [acknowledged, setAcknowledged] = useState(false);
  useEffect(() => {
    if (!open) setAcknowledged(false);
  }, [open]);
  const needsAck = selection.includesProtected;
  return (
    <Dialog open={open} onOpenChange={(next) => !next && !busy && onCancel()}>
      <DialogContent
        container={container}
        className="sm:w-[520px]"
        onEscapeKeyDown={(event) => busy && event.preventDefault()}
        onPointerDownOutside={(event) => busy && event.preventDefault()}
      >
        <DialogHeader>
          <DialogTitle>永久删除所选内容？</DialogTitle>
          <DialogDescription>
            预计释放 {formatBytes(selection.estimatedBytes)}。文件不会移到废纸篓，删除后无法恢复。执行前会逐项重新核对，扫描后发生变化或正在使用的文件会保留。
          </DialogDescription>
        </DialogHeader>

        <ul className="storage-confirm-list">
          {selection.selectedItems.map((item) => (
            <li key={item.id}>
              <span className="min-w-0 flex-1">
                <span className="flex items-center gap-1.5 font-medium text-[var(--codey-text)]">
                  {item.isProtected && <IconLock size={12} className="shrink-0 text-[var(--codey-red)]" aria-label="受保护" />}
                  <span className="min-w-0">{item.title}</span>
                </span>
                <span className="block text-[var(--codey-muted)]">{item.impact}</span>
              </span>
              <span className="storage-path-size tabular-nums">{formatItemSize(item.sizeBytes)}</span>
            </li>
          ))}
        </ul>

        {selection.includesRequestLogs && (
          <Callout tone="warning" icon={<IconAlertTriangle size={15} />} title="包含全部本地请求日志">
            <p className="storage-callout-text">请求明细，以及依赖它们的历史用量、速度和错误统计会一并清空。清理期间暂停写入，完成后按原设置恢复。</p>
          </Callout>
        )}
        {selection.includesCodexCache && (
          <Callout tone="neutral" icon={<IconInfoCircle size={15} />} title="包含 Codex 缓存">
            <p className="storage-callout-text">支持在 Codex 运行时直接清理：正被读写或占用的文件会自动跳过，旧版运行副本和缓存需要时会重新准备或重建。</p>
          </Callout>
        )}
        {selection.includesDatabaseMaintenance && (
          <Callout tone="neutral" icon={<IconInfoCircle size={15} />} title="包含 Codex 数据库整理">
            <p className="storage-callout-text">会删除已删除会话的历史记录并回收数据库空闲页，可能需要几十秒；期间 Codex 的写入会短暂等待，不影响现有会话。</p>
          </Callout>
        )}
        {needsAck && (
          <Callout tone="danger" icon={<IconLock size={15} />} title={`包含受保护内容 ${formatBytes(selection.protectedBytes)}`}>
            <p className="storage-callout-text">
              这些内容可能是待安装的更新包、最近的启动配置备份或唯一的会话正文，删除后对应的回退、重试或恢复能力会消失。正在使用或被引用的部分仍会保留。
            </p>
            <Checkbox
              className="mt-1.5"
              checked={acknowledged}
              disabled={busy}
              onCheckedChange={(value) => setAcknowledged(value === true)}
            >
              我了解风险，仍然删除这些受保护内容
            </Checkbox>
          </Callout>
        )}
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onCancel}>
            取消
          </Button>
          <Button variant="destructive" loading={busy} disabled={needsAck && !acknowledged} onClick={onConfirm}>
            {busy ? "正在删除…" : "永久删除"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/* ---------------------------------------------------------------- 页面 */

function StorageCleanupPageComponent({ active = true, container }: { active?: boolean; container?: HTMLElement | null }) {
  const controller = useStorageCleanupController(active);
  const { phase, report, selection, progress, executionReport, error, notice } = controller;
  const [tab, setTab] = useState<TabKey>("cleanup");

  const scanning = phase === "scanning";
  const busy = scanning || phase === "executing";
  const breakdown = useMemo(
    () => computeStorageBreakdown(report, selection),
    [report, selection],
  );
  const cleanableCount = (report?.recommended.length ?? 0) + (report?.manual.length ?? 0);
  const protectedCount = report?.protected.length ?? 0;
  const overridableCount = report?.protected.filter((item) => item.overridable).length ?? 0;
  const reveal = (path: string) => void controller.revealPath(path);

  return (
    <>
      <SettingsPageHeader
        id="storage-cleanup-title"
        title="存储清理"
        icon={<IconDatabaseExport size={15} />}
        description="查看 Codex 与 Codey 数据目录的空间去向。已删除会话的关联残留列入建议，通用缓存需按需选择。"
        actions={
          scanning ? (
            <Button size="sm" variant="outline" onClick={controller.cancelScan}>
              <IconX size={14} aria-hidden="true" />
              <span>取消扫描</span>
            </Button>
          ) : (
            <Button size="sm" variant="outline" disabled={busy} onClick={() => void controller.startScan()}>
              <IconRefresh size={14} aria-hidden="true" />
              <span>{report ? "重新扫描" : "开始扫描"}</span>
            </Button>
          )
        }
      />

      <StorageSummary
        report={report}
        breakdown={breakdown}
        scanning={scanning}
        progress={progress}
        onCancel={controller.cancelScan}
      />

      {(executionReport || (error) || notice || (report?.unscannedScopes.length ?? 0) > 0) && (
        <div className="storage-callouts">
          {executionReport && <ExecutionResult execution={executionReport} onDismiss={controller.dismissExecution} />}
          {error && (
            <Callout
              tone="danger"
              icon={<IconAlertTriangle size={16} />}
              title="操作没有完成"
              action={
                !busy && (
                  <Button variant="outline" size="xs" onClick={() => void controller.startScan()}>
                    重新扫描
                  </Button>
                )
              }
            >
              <p className="storage-callout-text">{error}</p>
            </Callout>
          )}
          {notice && !error && (
            <Callout tone="neutral" icon={<IconInfoCircle size={16} />} title={notice} onDismiss={controller.dismissNotice} />
          )}
          {report && report.unscannedScopes.length > 0 && (
            <Callout tone="warning" icon={<IconAlertTriangle size={16} />} title={`${report.unscannedScopes.length} 个目录未能扫描，其余结果不受影响`}>
              <ul className="storage-outcome-list">
                {report.unscannedScopes.map((scope) => (
                  <li key={`${scope.scope}:${scope.path}`}>
                    <span className="min-w-0">
                      <span className="font-medium text-[var(--codey-text)]">{scope.scope}</span>
                      <span className="block text-[var(--codey-muted)]">{scope.reason}</span>
                      <code className="storage-path">{scope.path}</code>
                    </span>
                  </li>
                ))}
              </ul>
            </Callout>
          )}
        </div>
      )}

      <section className="storage-main" aria-label="扫描结果" aria-busy={scanning}>
        <Tabs selectedKey={tab} onSelectionChange={(key) => setTab(String(key) as TabKey)} className="storage-tabs">
          <Tabs.ListContainer className="storage-tabs-container">
            <Tabs.List aria-label="扫描结果分类">
              <Tabs.Tab id="cleanup">
                可清理{report ? <span className="storage-tab-count">{cleanableCount}</span> : null}
                <Tabs.Indicator />
              </Tabs.Tab>
              <Tabs.Tab id="protected">
                受保护{report ? <span className="storage-tab-count">{protectedCount}</span> : null}
                <Tabs.Indicator />
              </Tabs.Tab>
              <Tabs.Tab id="overview">
                空间占用
                <Tabs.Indicator />
              </Tabs.Tab>
            </Tabs.List>
          </Tabs.ListContainer>

          <Tabs.Panel id="cleanup" className={`storage-panel${scanning && report ? " is-stale" : ""}`}>
            {!report ? (
              scanning ? <ListSkeleton /> : (
                <EmptyState icon={<IconDatabaseExport size={20} />} title="尚未扫描">
                  扫描只读取文件信息，不会改动任何内容。用户项目目录不在清理范围内。
                </EmptyState>
              )
            ) : cleanableCount === 0 ? (
              <EmptyState icon={<IconCircleCheck size={20} />} title="没有需要清理的内容">
                可以在空间占用中查看各目录的大小。
              </EmptyState>
            ) : (
              <>
                <CleanupGroup
                  title="建议清理"
                  hint="可以重新生成或当前版本已不再使用，默认勾选"
                  items={report.recommended}
                  controller={controller}
                  disabled={busy}
                />
                <CleanupGroup
                  title="按需清理"
                  hint="会失去历史记录、旧备份或需要重新下载，确认后再勾选"
                  items={report.manual}
                  controller={controller}
                  disabled={busy}
                />
              </>
            )}
          </Tabs.Panel>

          <Tabs.Panel id="protected" className={`storage-panel${scanning && report ? " is-stale" : ""}`}>
            {!report ? (
              <ListSkeleton />
            ) : protectedCount === 0 ? (
              <EmptyState icon={<IconLock size={20} />} title="没有受保护的项目">
                正在使用、仍在保留期内或需要人工核对的文件会列在这里。
              </EmptyState>
            ) : (
              <div className="storage-group">
                <p className="storage-group-hint">
                  默认不会删除，也不计入可释放空间。带勾选框的条目可以手动删除，删除前需要再次确认；带锁的条目正在使用或被引用，始终保留。
                </p>
                <ul className="storage-list">
                  {report.protected.map((item) => (
                    <ProtectedItemRow
                      key={item.id}
                      item={item}
                      selectedIds={controller.selectedIds}
                      disabled={busy}
                      onToggle={controller.toggleItem}
                      onReveal={reveal}
                    />
                  ))}
                </ul>
              </div>
            )}
          </Tabs.Panel>

          <Tabs.Panel id="overview" className={`storage-panel${scanning && report ? " is-stale" : ""}`}>
            {!report ? (
              <ListSkeleton />
            ) : report.overview.length === 0 ? (
              <EmptyState icon={<IconInfoCircle size={20} />} title="没有可统计的目录" />
            ) : (
              report.overview.map((root) => <OverviewRoot key={root.id} root={root} onReveal={reveal} />)
            )}
          </Tabs.Panel>
        </Tabs>
      </section>

      {report && tab !== "overview" && (cleanableCount > 0 || overridableCount > 0) && (
        <SelectionBar
          selection={selection}
          disabled={busy}
          onReset={controller.resetSelection}
          onClear={controller.clearSelection}
          onConfirm={controller.openConfirm}
        />
      )}

      <ConfirmDialog
        open={phase === "confirming" || phase === "executing"}
        busy={phase === "executing"}
        selection={selection}
        container={container}
        onCancel={controller.closeConfirm}
        onConfirm={() => void controller.confirmDelete()}
      />
    </>
  );
}

export const StorageCleanupPage = memo(StorageCleanupPageComponent);
