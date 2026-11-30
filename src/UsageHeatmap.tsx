import { useMemo, useRef, useState } from "react";
import { Select } from "./components/ui";
import { formatUsageNumber, usageHeatmap, type LogAnalytics } from "./usageAnalysis";
import { formatCompactUsageNumber } from "./usageFormatters";

const dateLabel = (timestamp: number) => new Date(timestamp).toISOString().slice(0, 10);
const describeDay = (day: ReturnType<typeof usageHeatmap>["days"][number]) =>
  `${dateLabel(day.timestampUnixMs)} UTC · ${day.total === 0 ? "无请求" : `${formatUsageNumber(day.totalTokensSum)} Token · ${formatUsageNumber(day.total)} 次请求${day.totalTokensKnownCount < day.total ? ` · ${formatUsageNumber(day.total - day.totalTokensKnownCount)} 次未上报` : ""}`}${day.partial ? " · 仅含所选时间范围" : ""}`;
const weekdays = ["一", "二", "三", "四", "五", "六", "日"];

export function UsageHeatmap({ stats, onInspect }: { stats: LogAnalytics; onInspect?: (timestampUnixMs: number) => void }) {
  const [selectedYear, setSelectedYear] = useState<number>();
  const [selectedDay, setSelectedDay] = useState<number>();
  const [hoveredDay, setHoveredDay] = useState<number>();
  const [focusIndex, setFocusIndex] = useState(0);
  const grid = useRef<HTMLDivElement>(null);
  const map = useMemo(() => usageHeatmap(stats, selectedYear), [stats, selectedYear]);
  // 短范围用按周排列的日历卡片，长范围用逐列一周的年度热力图。
  const compact = map.days.length <= 42;
  const offset = map.days.length ? (new Date(map.days[0].timestampUnixMs).getUTCDay() + 6) % 7 : 0;
  const cells = useMemo(
    () =>
      map.days.map((day) => {
        const date = new Date(day.timestampUnixMs);
        return {
          day,
          label: describeDay(day),
          utcDate: date.getUTCDate(),
          utcMonth: date.getUTCMonth() + 1,
        };
      }),
    [map.days],
  );
  const yearOptions = useMemo(
    () => map.years.map((year) => ({ value: year, label: `${year} 年` })),
    [map.years],
  );
  const activeDay = hoveredDay ?? selectedDay;
  const activeCell = activeDay == null ? undefined : cells.find(({ day }) => day.timestampUnixMs === activeDay);
  if (!map.available) return <p className="usage-scope">暂无每日数据，请刷新或切换到直方图查看趋势。</p>;
  const clampedFocusIndex = Math.min(focusIndex, map.days.length - 1);
  const activeDays = map.days.filter((day) => day.total > 0).length;
  const inspectDay = onInspect && activeCell && activeCell.day.timestampUnixMs === selectedDay && activeCell.day.total > 0 ? activeCell.day.timestampUnixMs : undefined;
  return <div className={`usage-heatmap${compact ? " is-compact" : ""}`}>
    <div className="usage-heatmap-heading">
      <span className="usage-heatmap-stats"><strong>{activeDays}</strong> / {map.days.length} 天有请求<span aria-hidden="true">·</span>单日最高 <strong>{formatUsageNumber(map.peak)}</strong> Token</span>
      {map.years.length > 1 && <Select className="usage-heatmap-year" aria-label="热力图年份" value={map.year} optionList={yearOptions} onChange={(year) => { setSelectedYear(Number(year)); setSelectedDay(undefined); setHoveredDay(undefined); }} />}
    </div>
    <div className="usage-heatmap-scroll" tabIndex={compact ? undefined : 0} aria-label={compact ? undefined : "每日用量日历，可横向滚动"}>
      <div className={compact ? "usage-heatmap-compact" : "usage-heatmap-calendar"}>
        {compact
          ? <div className="usage-heatmap-weekhead" aria-hidden="true">{weekdays.map((label) => <span key={label}>周{label}</span>)}</div>
          : <div className="usage-heatmap-weekdays" aria-hidden="true">{weekdays.map((label, index) => <span key={label}>{index % 2 === 0 ? label : ""}</span>)}</div>}
        <div
          ref={grid}
          className="usage-heatmap-days"
          style={compact ? undefined : { gridTemplateColumns: `repeat(${Math.ceil((offset + map.days.length) / 7)}, var(--usage-heat-cell))` }}
          onPointerLeave={() => setHoveredDay(undefined)}
          onKeyDown={(event) => {
            const step = event.key === "ArrowRight" ? (compact ? 1 : 7) : event.key === "ArrowLeft" ? (compact ? -1 : -7) : event.key === "ArrowDown" ? (compact ? 7 : 1) : event.key === "ArrowUp" ? (compact ? -7 : -1) : 0;
            if (!step && event.key !== "Home" && event.key !== "End") return;
            event.preventDefault();
            const next = event.key === "Home" ? 0 : event.key === "End" ? map.days.length - 1 : Math.max(0, Math.min(map.days.length - 1, focusIndex + step));
            setFocusIndex(next);
            grid.current?.querySelectorAll<HTMLButtonElement>(".usage-heatmap-cell")[next]?.focus();
          }}
        >
          {Array.from({ length: offset }, (_, index) => <span className="usage-heatmap-spacer" key={`empty-${index}`} />)}
          {cells.map(({ day, label, utcDate, utcMonth }, index) => <div className="usage-heatmap-day" key={day.timestampUnixMs}>
            {!compact && (utcDate === 1 || index === 0) && <span className="usage-heatmap-month" aria-hidden="true" style={{ "--usage-heat-row": (index + offset) % 7 } as React.CSSProperties}>{utcMonth}月</span>}
            <button
              type="button"
              className={`usage-heatmap-cell usage-heat-${day.level}${day.partial ? " is-partial" : ""}`}
              title={compact ? undefined : label}
              aria-label={label}
              aria-pressed={selectedDay === day.timestampUnixMs}
              tabIndex={index === clampedFocusIndex ? 0 : -1}
              onPointerEnter={(event) => { if (event.pointerType === "mouse") setHoveredDay(day.timestampUnixMs); }}
              onFocus={() => { setFocusIndex(index); setHoveredDay(day.timestampUnixMs); }}
              onBlur={() => setHoveredDay((current) => current === day.timestampUnixMs ? undefined : current)}
              onClick={() => setSelectedDay(day.timestampUnixMs)}
            >
              {compact ? <>
                <span className="usage-heatmap-date" aria-hidden="true">{utcDate === 1 || index === 0 ? `${utcMonth}/${utcDate}` : utcDate}</span>
                <span className="usage-heatmap-value" aria-hidden="true">{day.total === 0 ? "" : day.totalTokensSum == null ? "未上报" : formatCompactUsageNumber(day.totalTokensSum)}</span>
              </> : null}
            </button>
          </div>)}
        </div>
      </div>
    </div>
    <div className="usage-heatmap-footer">
      <p className="usage-heatmap-selection" aria-live="polite">
        <span>{activeCell ? activeCell.label : "悬停或聚焦方格查看用量，方向键切换日期，点击可保留信息。"}</span>
        {onInspect && inspectDay != null && <button type="button" className="usage-link" onClick={() => onInspect(inspectDay)}>在直方图中查看 →</button>}
      </p>
      <div className="usage-heatmap-key" aria-label="颜色图例"><span>少</span>{[1, 2, 3, 4].map((level) => <i key={level} className={`usage-heat-${level}`} />)}<span>多</span><i className="usage-heat-empty" /><span>无请求</span><i className="usage-heat-zero" /><span>零</span><i className="usage-heat-unknown" /><span>未上报</span></div>
    </div>
  </div>;
}
