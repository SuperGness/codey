import { useEffect, useRef, useState } from "react";
import { IconAlertTriangle, IconArrowLeft, IconChartDonut, IconInfoCircle, IconRefresh } from "@tabler/icons-react";
import { Button } from "./components/ui";
import { invoke } from "./api";
import { withTimeout } from "./appUtils";
import { formatUsageNumber, observeUsageRequest, usageCoverage, usageQuery, type LogAnalytics, type UsageLoadState } from "./usageAnalysis";
import { UsageHeatmap } from "./UsageHeatmap";
import { UsageTimeline } from "./UsageTimeline";
import { UsageModelBreakdown } from "./UsageModelBreakdown";
import { UsageDateFilter, usageDatesLabel, usageDatesQuery, usagePresetDates, type UsageDates } from "./UsageDateFilter";
import { formatUsageUtcMinute as utc, formatUsagePercent } from "./usageFormatters";

export function UsageAnalysisHeader({ onBack }: { onBack: () => void }) {
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { heading.current?.focus(); }, []);
  return <header className="usage-analysis-topbar">
    <Button variant="ghost" size="icon" className="usage-back" aria-label="返回线路与模型" onPress={onBack}><IconArrowLeft size={20} aria-hidden="true" /></Button>
    <div className="usage-analysis-heading"><h1 ref={heading} tabIndex={-1} id="usage-analysis-title">用量分析</h1><p>模型消耗与使用趋势</p></div>
  </header>;
}

function UsageSkeleton() {
  return <div className="usage-skeleton" role="status">
    <span className="sr-only">正在统计用量…</span>
    <div className="usage-kpis" aria-hidden="true">{[0, 1, 2, 3].map((index) => <div className="usage-kpi" key={index}><i /><b /><i /></div>)}</div>
    <div className="usage-card" aria-hidden="true"><i /><b className="usage-skeleton-chart" /></div>
  </div>;
}

export function UsageAnalysisPanel() {
  const [range, setRange] = useState<UsageDates>(() => usagePresetDates("7d"));
  const [revision, setRevision] = useState(0);
  const [chart, setChart] = useState<"heatmap" | "bars">("bars");
  const [state, setState] = useState<UsageLoadState>({ loading: true, data: null, error: "" });
  const [focusAt, setFocusAt] = useState<number>();
  // 重新统计期间保留上一次结果并弱化显示，避免整页闪烁和滚动位置丢失。
  const lastData = useRef<LogAnalytics | null>(null);
  useEffect(() => observeUsageRequest(
    () => withTimeout(invoke<LogAnalytics>("query_route_request_log_stats", usageQuery(usageDatesQuery(range))), 30_000, "统计请求超时，请稍后重试。"),
    setState,
  ), [range, revision]);
  const reload = () => { setState({ loading: true, data: null, error: "" }); setRevision((value) => value + 1); };
  if (state.data) lastData.current = state.data;
  else if (state.error) lastData.current = null;
  const stats = state.data ?? (state.loading ? lastData.current : null);
  const refreshing = state.loading && stats != null;
  const health = stats?.recordingHealth;
  const dropped = health ? health.droppedFull + health.droppedClosed + health.writeDropped : 0;
  const partial = health && (health.sampleRatePerMillion < 1_000_000 || health.sampledOut > 0 || dropped > 0 || health.writeFailures > 0 || health.observerPanics > 0 || health.writerPanics > 0 || health.shutdownTimeouts > 0);
  const totalTokens = stats?.totalTokensSum;
  // 各字段独立汇总，仅用同一刻度比较输入、输出，不推算总量或缓存占比。
  const tokenComparisonMax = Math.max(stats?.inputTokensSum ?? 0, stats?.outputTokensSum ?? 0);
  const averageTokens = stats && totalTokens != null && stats.totalTokensKnownCount > 0 ? Math.round(totalTokens / stats.totalTokensKnownCount) : null;
  const coverage = stats && stats.total > 0 ? Math.min(1, Math.max(0, stats.totalTokensKnownCount / stats.total)) : null;
  // 同一范围刷新时保留图表内的选中与窗口位置；范围变化后重新定位到最近请求。
  const chartKey = stats ? `${stats.fromUnixMs}:${stats.toUnixMs}` : "";
  const notices = stats?.queryable ? [
    health && !health.active ? `${health.enabled ? "日志记录已停止，请检查记录状态；" : "日志记录未开启；"}仍可查看已保留的历史用量。` : "",
    partial ? "当前记录周期存在采样、丢弃或写入异常，统计仅反映已保存记录，不能代表全部请求。" : "",
    health && health.pendingEntries > 0 ? `有 ${formatUsageNumber(health.pendingEntries)} 条日志等待写入，可稍后刷新。` : "",
  ].filter(Boolean) : [];

  return <section className="usage-analysis" aria-labelledby="usage-analysis-title">
    <div className="usage-toolbar">
      <UsageDateFilter value={range} onChange={(value) => {
        if (usageDatesLabel(value) !== usageDatesLabel(range)) { setState({ loading: true, data: null, error: "" }); setFocusAt(undefined); setRange(value); }
      }} />
      <div className="usage-toolbar-actions">
        {stats && <span className="usage-toolbar-range" title="统计范围（UTC，不含结束时间）">{utc(stats.fromUnixMs)} – {utc(stats.toUnixMs)} UTC</span>}
        <Button variant="outline" size="sm" className="usage-refresh" loading={state.loading} onClick={reload}>{state.loading ? null : <IconRefresh size={14} aria-hidden="true" />}刷新</Button>
      </div>
    </div>
    <div className={`usage-body${refreshing ? " is-refreshing" : ""}`} aria-live="polite" aria-busy={state.loading}>
      {state.loading && !stats ? <UsageSkeleton />
        : state.error ? <div className="usage-state usage-error" role="alert"><IconAlertTriangle size={28} aria-hidden="true" /><strong>用量分析加载失败</strong><p>{state.error}</p><Button variant="outline" size="sm" onClick={reload}>重试</Button></div>
        : stats?.queryable === false ? <div className="usage-state"><IconInfoCircle size={28} aria-hidden="true" /><strong>当前日志暂不可统计</strong><p>{stats.reason === "ndjson_not_queryable" ? "当前日志格式不支持在线统计。返回线路与模型，重新开启日志记录后重试。" : "请检查日志记录状态后重试。"}</p><Button variant="outline" size="sm" onClick={reload}>重试</Button></div>
        : stats ? <>
          {notices.length > 0 && <div className="usage-notices">{notices.map((text) => <p className="usage-notice" key={text}><IconAlertTriangle size={15} aria-hidden="true" /><span>{text}</span></p>)}</div>}
          {stats.total === 0 ? <div className="usage-state"><IconChartDonut size={32} aria-hidden="true" /><strong>所选范围暂无请求日志</strong><span>可切换到全部历史，或开启日志记录后发起请求。</span></div> : <>
            <div className="usage-kpis" role="group" aria-label="用量概览">
              <div className="usage-kpi usage-kpi-total">
                <span className="usage-kpi-label">总 Token</span>
                <strong>{formatUsageNumber(totalTokens)}</strong>
                <div className="usage-kpi-meter" aria-hidden="true"><span style={{ width: `${(coverage ?? 0) * 100}%` }} /></div>
                <small>覆盖率 {usageCoverage(stats.total, stats.totalTokensKnownCount)} · {formatUsageNumber(stats.totalTokensKnownCount)} / {formatUsageNumber(stats.total)} 条已知</small>
              </div>
              {([
                { key: "input", label: "输入 Token", value: stats.inputTokensSum, detail: `含缓存 ${formatUsageNumber(stats.cachedTokensSum)}（已计入输入）` },
                { key: "output", label: "输出 Token", value: stats.outputTokensSum, detail: "上游已上报用量" },
              ] as const).map(({ key, label, value, detail }) => <div className={`usage-kpi usage-kpi-${key}`} key={key}>
                <span className="usage-kpi-label"><i aria-hidden="true" />{label}</span>
                <strong>{formatUsageNumber(value)}</strong>
                <div className={`usage-kpi-meter${value == null ? " is-unknown" : ""}`} aria-hidden="true">{value != null && value > 0 && <span style={{ width: `${value / tokenComparisonMax * 100}%` }} />}</div>
                <small>{detail}</small>
              </div>)}
              <div className="usage-kpi usage-kpi-requests">
                <span className="usage-kpi-label">请求数</span>
                <strong>{formatUsageNumber(stats.total)}</strong>
                <div className="usage-kpi-split" aria-hidden="true">{stats.total > 0 && <><span className="is-ok" style={{ flexGrow: stats.succeededCount }} /><span className="is-failed" style={{ flexGrow: Math.max(0, stats.total - stats.succeededCount) }} /></>}</div>
                <small>成功率 {formatUsagePercent(stats.successRate)}{averageTokens != null ? ` · 平均 ${formatUsageNumber(averageTokens)} Token/次` : ""}</small>
              </div>
            </div>
            {stats.totalTokensKnownCount < stats.total && <p className="usage-footnote">部分请求未上报总 Token，用量与占比仅基于已知数据；— 表示未上报。</p>}
            <section className="usage-card usage-trend-card" aria-labelledby="usage-trend-title">
              <div className="usage-card-heading">
                <div><h2 id="usage-trend-title">Token 趋势</h2><p>{utc(stats.fromUnixMs)} 至 {utc(stats.toUnixMs)} UTC（不含结束时间）</p></div>
                <div className="usage-chart-switch usage-segmented" role="group" aria-label="趋势图类型">
                  <Button size="xs" variant="ghost" aria-pressed={chart === "bars"} onPress={() => setChart("bars")}>直方图</Button>
                  <Button size="xs" variant="ghost" aria-pressed={chart === "heatmap"} onPress={() => setChart("heatmap")}>热力图</Button>
                </div>
              </div>
              {chart === "heatmap" && <UsageHeatmap key={chartKey} stats={stats} onInspect={(timestamp) => {
                // 定位到当日用量最高的分桶；当日均未上报时退回第一个有请求的分桶。
                const active = stats.trend.filter((bucket) => bucket.total > 0 && bucket.timestampUnixMs + stats.bucketMs > timestamp && bucket.timestampUnixMs < timestamp + 86_400_000);
                const best = active.reduce<typeof active[number] | undefined>((top, bucket) => !top || (bucket.totalTokensSum ?? -1) > (top.totalTokensSum ?? -1) ? bucket : top, undefined);
                setFocusAt(Math.max(timestamp, best?.timestampUnixMs ?? timestamp));
                setChart("bars");
              }} />}
              {stats.trend.length ? <>
                {chart === "bars" && <UsageTimeline key={`${chartKey}:${focusAt ?? ""}`} stats={stats} focusTimestamp={focusAt} />}
                <details className="usage-trend-details"><summary>查看趋势明细</summary><div className="usage-table-scroll"><table><thead><tr><th>分桶起点（UTC）</th><th>请求数</th><th>Token</th></tr></thead><tbody>{stats.trend.map((bucket) => <tr key={bucket.timestampUnixMs}><td>{utc(bucket.timestampUnixMs)}</td><td>{formatUsageNumber(bucket.total)}</td><td>{formatUsageNumber(bucket.totalTokensSum)}</td></tr>)}</tbody></table></div></details>
              </> : <p className="usage-scope">暂无趋势数据</p>}
            </section>
            <UsageModelBreakdown stats={stats} />
          </>}
        </> : null}
    </div>
    <footer className="usage-context"><IconInfoCircle size={15} aria-hidden="true" /><p><strong>统计口径</strong>数据来自已保留的请求日志，仅统计经过 Codey 路由的请求，不包含官方直连；清理日志会影响历史统计。各项按已上报数据分别汇总，上报范围可能不同，输入与输出之和不一定等于总 Token；图表时间均为 UTC。</p></footer>
  </section>;
}
