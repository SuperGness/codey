import { useMemo, useRef, useState } from "react";
import { IconChevronLeft, IconChevronRight, IconClock, IconTrendingUp } from "@tabler/icons-react";
import { Button } from "./components/ui";
import { formatUsageNumber, usageTrend, type LogAnalytics } from "./usageAnalysis";
import { usageTimelineView } from "./usageTimelineView";
import { formatUsageUtcMinute as utc, formatUsageShortDate as shortDate, formatCompactUsageNumber as compactNumber, formatUsageTime } from "./usageFormatters";

const hourMs = 3_600_000;
const dayMs = 86_400_000;
const bucketLabel = (bucketMs: number) =>
  bucketMs % dayMs === 0 ? `每 ${formatUsageNumber(bucketMs / dayMs)} 天一组` : `每 ${formatUsageNumber(bucketMs / hourMs)} 小时一组`;

const pad2 = (value: number) => String(value).padStart(2, "0");
const tickDate = (timestamp: number) => { const date = new Date(timestamp); return `${date.getUTCMonth() + 1}/${date.getUTCDate()}`; };
const tickTime = (timestamp: number) => { const date = new Date(timestamp); return `${pad2(date.getUTCHours())}:${pad2(date.getUTCMinutes())}`; };

export function UsageTimeline({ stats, focusTimestamp }: { stats: LogAnalytics; focusTimestamp?: number }) {
  const view = useMemo(() => usageTimelineView(stats), [stats]);
  const whole = useMemo(() => usageTrend(stats), [stats]);
  const focusLength = view?.focusLength ?? 24;
  const initialIndex = view ? (focusTimestamp != null ? view.indexOf(focusTimestamp) : view.latestIndex) : 0;
  const [selectedIndex, setSelectedIndex] = useState(initialIndex);
  const [hoveredIndex, setHoveredIndex] = useState<number>();
  const [windowStart, setWindowStart] = useState(Math.max(0, focusTimestamp != null ? initialIndex - Math.floor(focusLength / 2) : initialIndex - focusLength + 1));
  const [showAll, setShowAll] = useState(false);
  const plot = useRef<HTMLDivElement>(null);
  // 拖动概览窗口时记录指针相对窗口左缘的位置，避免抓取后窗口跳动。
  const drag = useRef<number | null>(null);
  const frame = useMemo(
    () => (view ? view.windowAt(windowStart, showAll ? view.count : view.focusLength) : null),
    [view, windowStart, showAll],
  );
  const plotStyle = useMemo(
    () => (frame ? { gridTemplateColumns: frame.buckets.map((bucket) => `${bucket.end - bucket.start}fr`).join(" ") } : undefined),
    [frame],
  );
  const baseBars = useMemo(() => {
    if (!view || !frame) return [];
    const peak = Math.max(1, view.peak ?? 0);
    return frame.buckets.map((bucket) => {
      const stateClass = bucket.total === 0 ? " is-empty" : bucket.tokens == null ? " is-unknown" : bucket.tokens === 0 ? " is-zero" : "";
      const baseClassName = `usage-timeline-bucket${stateClass}`;
      const ariaLabel = `${utc(bucket.start)} 至 ${utc(bucket.end)} UTC，不含结束时间，${bucket.total === 0 ? "无请求" : `${formatUsageNumber(bucket.total)} 次请求，${bucket.tokens == null ? "用量未上报" : `${formatUsageNumber(bucket.tokens)} Token`}`}`;
      const height = bucket.tokens != null && bucket.tokens > 0 ? bucket.tokens / peak * 100 : 0;
      const barContent = (
        <>
          <span className="usage-timeline-bar" style={{ height: height > 0 ? `${height}%` : undefined }} />
          {bucket.index === view.peakIndex && <span className="usage-timeline-peak-dot" aria-hidden="true" style={{ bottom: `${height}%` }} />}
        </>
      );
      const onPointerEnter = (event: React.PointerEvent<HTMLButtonElement>) => { if (event.pointerType === "mouse") setHoveredIndex(bucket.index); };
      const onFocus = () => { setHoveredIndex(undefined); setSelectedIndex(bucket.index); };
      const onClick = () => setSelectedIndex(bucket.index);
      const idleElement = (
        <button
          type="button"
          key={bucket.timestamp}
          data-bucket-index={bucket.index}
          className={baseClassName}
          tabIndex={-1}
          aria-label={ariaLabel}
          aria-pressed={false}
          onPointerEnter={onPointerEnter}
          onFocus={onFocus}
          onClick={onClick}
        >
          {barContent}
        </button>
      );
      return { bucket, height, baseClassName, ariaLabel, barContent, onPointerEnter, onFocus, onClick, idleElement };
    });
  }, [view, frame]);
  const activeIndex = hoveredIndex ?? selectedIndex;
  const barElements = useMemo(
    () => baseBars.map((entry) => {
      const isActive = entry.bucket.index === activeIndex;
      const isSelected = entry.bucket.index === selectedIndex;
      if (!isActive && !isSelected) return entry.idleElement;
      const className = `${entry.baseClassName}${isActive ? " is-active" : ""}${isSelected ? " is-selected" : ""}`;
      return (
        <button
          type="button"
          key={entry.bucket.timestamp}
          data-bucket-index={entry.bucket.index}
          className={className}
          tabIndex={isSelected ? 0 : -1}
          aria-label={entry.ariaLabel}
          aria-pressed={isSelected}
          onPointerEnter={entry.onPointerEnter}
          onFocus={entry.onFocus}
          onClick={entry.onClick}
        >
          {entry.barContent}
          {isActive && entry.bucket.total > 0 && <span className="usage-timeline-value" aria-hidden="true" style={{ bottom: `${entry.height}%` }}>{entry.bucket.tokens == null ? "未上报" : compactNumber(entry.bucket.tokens)}</span>}
        </button>
      );
    }),
    [baseBars, activeIndex, selectedIndex],
  );
  const minimapSvg = useMemo(
    () => (
      <svg viewBox="0 0 800 34" preserveAspectRatio="none">
        {whole.bars.map((bucket) => (
          <rect
            key={bucket.timestampUnixMs}
            x={bucket.x}
            y={32 - (bucket.tokensUnknown ? 3 : Math.max(1, bucket.height / 128 * 29))}
            width={bucket.width}
            height={bucket.tokensUnknown ? 3 : Math.max(1, bucket.height / 128 * 29)}
            className={bucket.tokensUnknown ? "is-unknown" : ""}
          />
        ))}
      </svg>
    ),
    [whole.bars],
  );
  if (!view || !frame) return <p className="usage-scope">暂无趋势数据</p>;
  const dateLabel = (timestamp: number) => shortDate(timestamp, view.spansYears);
  const selected = view.bucketAt(activeIndex);
  const endLabel = selected.end - selected.start < dayMs && new Date(selected.start).getUTCDate() === new Date(selected.end).getUTCDate() ? formatUsageTime(selected.end) : dateLabel(selected.end);
  const start = frame.buckets[0].start;
  const end = frame.buckets[frame.length - 1].end;
  const span = stats.toUnixMs - stats.fromUnixMs;
  const zoomable = view.count > view.focusLength;
  const hourly = stats.bucketMs < dayMs;
  const tickStep = Math.max(1, Math.ceil(frame.length / 7));
  const stateLabel = selected.total === 0 ? "无请求" : selected.tokens == null ? "用量未上报" : selected.tokens === 0 ? "已知用量为零" : "已上报用量合计";
  const sharePeak = view.peak != null && view.peak > 0 && selected.tokens != null ? selected.tokens / view.peak * 100 : null;
  const jump = (index: number) => {
    setSelectedIndex(index);
    setHoveredIndex(undefined);
    if (!showAll) setWindowStart(Math.max(0, index - Math.floor(view.focusLength / 2)));
  };
  const moveWindow = (offset: number) => {
    const next = view.windowAt(offset, frame.length);
    setWindowStart(next.offset);
    setHoveredIndex(undefined);
    setSelectedIndex(Math.max(next.offset, Math.min(next.offset + next.length - 1, selectedIndex)));
  };
  const minimapFraction = (event: React.PointerEvent<HTMLDivElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    return rect.width > 0 ? Math.max(0, Math.min(1, (event.clientX - rect.left) / rect.width)) : 0;
  };
  return <div className="usage-timeline">
    <div className="usage-timeline-toolbar">
      <div className="usage-timeline-meta">
        <span className="usage-chip"><IconClock size={13} aria-hidden="true" />{bucketLabel(stats.bucketMs)}</span>
        {view.peakIndex != null
          ? <button type="button" className="usage-chip usage-chip-action" onClick={() => jump(view.peakIndex!)} aria-label={`定位分组峰值，${formatUsageNumber(view.peak)} Token`}>
            <IconTrendingUp size={13} aria-hidden="true" />峰值 <strong>{compactNumber(view.peak)}</strong><span>{dateLabel(view.bucketAt(view.peakIndex).start)}</span>{view.peakCount > 1 && <small>{view.peakCount} 组并列</small>}
          </button>
          : <span className="usage-chip">暂无已上报用量</span>}
      </div>
      <div className="usage-timeline-actions">
        {zoomable && <button type="button" className="usage-link" onClick={() => { setShowAll(!showAll); setWindowStart(Math.max(0, selectedIndex - Math.floor(view.focusLength / 2))); }}>{showAll ? "放大选中时段" : "查看全程"}</button>}
        <button type="button" className="usage-link" onClick={() => { setShowAll(false); setSelectedIndex(view.latestIndex); setHoveredIndex(undefined); setWindowStart(Math.max(0, view.latestIndex - view.focusLength + 1)); }}>最近请求</button>
      </div>
    </div>
    <div className={`usage-timeline-readout${hoveredIndex == null ? "" : " is-preview"}`} aria-live="polite" aria-atomic="true">
      <div className="usage-readout-time">
        <span>{hoveredIndex == null ? "选中时段" : "预览时段"} · UTC</span>
        <strong>{utc(selected.start)}<span> – {endLabel}</span></strong>
      </div>
      <div className="usage-readout-value usage-readout-tokens">
        <span>Token</span>
        <strong>{selected.total === 0 ? "—" : formatUsageNumber(selected.tokens)}</strong>
        <small>{stateLabel}{sharePeak != null && selected.tokens! > 0 ? ` · 峰值的 ${sharePeak.toFixed(0)}%` : ""}</small>
      </div>
      <div className="usage-readout-value">
        <span>请求数</span>
        <strong>{formatUsageNumber(selected.total)}</strong>
        <small>{selected.knownCount > 0 && selected.tokens != null ? `平均 ${formatUsageNumber(Math.round(selected.tokens / selected.knownCount))} Token/次` : "所选时段保留的记录"}</small>
      </div>
    </div>
    <div className="usage-timeline-chart">
      <div className="usage-timeline-scale" aria-hidden="true"><span style={{ top: "0%" }}>{compactNumber(view.peak)}</span><span style={{ top: "50%" }}>{compactNumber(view.peak == null ? null : view.peak / 2)}</span><span style={{ top: "100%" }}>0</span></div>
      <div className="usage-timeline-plot" ref={plot} onPointerLeave={() => setHoveredIndex(undefined)} role="group" aria-label="选择时间分组，左右方向键切换，Home 和 End 跳至范围两端" style={plotStyle} onKeyDown={(event) => {
        if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
        event.preventDefault();
        setHoveredIndex(undefined);
        const next = event.key === "Home" ? 0 : event.key === "End" ? view.count - 1 : Math.max(0, Math.min(view.count - 1, selectedIndex + (event.key === "ArrowRight" ? 1 : -1)));
        setSelectedIndex(next);
        if (next < frame.offset) setWindowStart(next);
        else if (next >= frame.offset + frame.length) setWindowStart(next - frame.length + 1);
        requestAnimationFrame(() => plot.current?.querySelector<HTMLButtonElement>(`[data-bucket-index="${next}"]`)?.focus());
      }}>
        {barElements}
      </div>
      <div className="usage-timeline-axis" aria-hidden="true" style={plotStyle}>{frame.buckets.map((bucket, index) => {
        if (index % tickStep !== 0) return <span key={bucket.timestamp} />;
        const date = tickDate(bucket.start);
        const showDate = hourly && (index === 0 || date !== tickDate(frame.buckets[index - tickStep].start));
        return <span key={bucket.timestamp}><b>{hourly ? tickTime(bucket.start) : date}</b>{showDate && <small>{date}</small>}</span>;
      })}</div>
    </div>
    {zoomable && <div className={`usage-timeline-navigator${showAll ? " is-disabled" : ""}`}>
      <Button variant="ghost" size="icon-sm" aria-label="上一段时间" disabled={showAll || frame.offset === 0} onPress={() => moveWindow(frame.offset - frame.length)}><IconChevronLeft size={14} /></Button>
      <div
        className="usage-timeline-minimap"
        onPointerDown={(event) => {
          if (showAll || event.button !== 0) return;
          const at = minimapFraction(event);
          const left = frame.offset / view.count;
          const width = frame.length / view.count;
          drag.current = at >= left && at <= left + width ? at - left : width / 2;
          event.currentTarget.setPointerCapture?.(event.pointerId);
          moveWindow(Math.round((at - drag.current) * view.count));
        }}
        onPointerMove={(event) => { if (drag.current != null) moveWindow(Math.round((minimapFraction(event) - drag.current) * view.count)); }}
        onPointerUp={() => { drag.current = null; }}
        onPointerCancel={() => { drag.current = null; }}
      >
        <div aria-hidden="true">{minimapSvg}</div>
        <span className="usage-timeline-window-indicator" aria-hidden="true" style={{ left: `${(start - stats.fromUnixMs) / span * 100}%`, width: `${(end - start) / span * 100}%` }} />
        <input type="range" className="usage-timeline-range" aria-label="移动时间窗口" aria-valuetext={`${dateLabel(start)} 至 ${dateLabel(end)} UTC`} min={0} max={view.count - frame.length} step={1} value={frame.offset} disabled={showAll} onChange={(event) => moveWindow(Number(event.target.value))} />
      </div>
      <Button variant="ghost" size="icon-sm" aria-label="下一段时间" disabled={showAll || frame.offset + frame.length >= view.count} onPress={() => moveWindow(frame.offset + frame.length)}><IconChevronRight size={14} /></Button>
    </div>}
    <div className="usage-timeline-footer">
      <div className="usage-timeline-legend"><span><i className="is-known" />已上报</span><span><i className="is-unknown" />未上报</span><span><i className="is-zero" />已知零</span><span><i className="is-empty" />无请求</span></div>
      <small>{zoomable ? `${dateLabel(stats.fromUnixMs)} — ${dateLabel(stats.toUnixMs)} · 显示 ${frame.length} / ${view.count} 组 · 拖动概览条平移` : "悬停预览 · 点击保留 · 方向键切换"}</small>
    </div>
  </div>;
}
