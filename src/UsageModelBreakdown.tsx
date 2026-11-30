import { useState } from "react";
import { IconChevronRight } from "@tabler/icons-react";
import { Button } from "./components/ui";
import { formatUsageNumber, usageSlices, type LogAnalytics, type LogSummary } from "./usageAnalysis";
import { formatUsageDuration, formatUsagePercent } from "./usageFormatters";

type Sort = "tokens" | "requests";
const paletteSize = 8;

function modelStats(summary: LogSummary) {
  const average = summary.totalTokensSum != null && summary.totalTokensKnownCount > 0 ? Math.round(summary.totalTokensSum / summary.totalTokensKnownCount) : null;
  return [
    { label: "输入 Token", value: formatUsageNumber(summary.inputTokensSum), hint: "含缓存输入" },
    { label: "输出 Token", value: formatUsageNumber(summary.outputTokensSum) },
    { label: "缓存 Token", value: formatUsageNumber(summary.cachedTokensSum), hint: "已计入输入" },
    { label: "平均每次", value: average == null ? "—" : `${formatUsageNumber(average)} Token`, hint: "基于已知总量" },
    { label: "成功率", value: formatUsagePercent(summary.successRate), hint: `${formatUsageNumber(summary.succeededCount)} / ${formatUsageNumber(summary.total)} 次成功` },
    { label: "平均耗时", value: formatUsageDuration(summary.avgDuration) },
    { label: "平均首字", value: formatUsageDuration(summary.avgTtft) },
    { label: "输出速度", value: summary.avgOutputTokensPerSecond == null ? "—" : `${summary.avgOutputTokensPerSecond.toFixed(1)} Token/s` },
  ];
}

export function UsageModelBreakdown({ stats }: { stats: LogAnalytics }) {
  const [sort, setSort] = useState<Sort>("tokens");
  const [expanded, setExpanded] = useState<string | null>(null);
  const [hovered, setHovered] = useState<string | null>(null);
  const total = stats.totalTokensSum;
  const percent = (tokens: number | null) => tokens != null && total != null && total > 0 ? tokens / total * 100 : null;
  // 颜色按 Token 排名分配，切换排序时同一模型保持同一颜色。
  const slices = usageSlices(stats).map((slice, index) => ({
    ...slice,
    id: `${slice.other ? "other" : "group"}:${slice.key}`,
    tone: slice.other ? "other" : String(index % paletteSize),
    rank: index + 1,
    share: percent(slice.tokens),
  }));
  const rows = sort === "tokens" ? slices : [...slices].sort((a, b) =>
    Number(a.other) - Number(b.other) || b.requests - a.requests || (b.tokens ?? -1) - (a.tokens ?? -1));
  const segments = slices.filter((slice) => slice.share != null && slice.share > 0);
  const extra = stats.groups.length > 12 || stats.groupsTruncated;

  return <section className="usage-card usage-model-card" aria-labelledby="usage-distribution-title">
    <div className="usage-card-heading">
      <div><h2 id="usage-distribution-title">模型用量</h2><p>共 {formatUsageNumber(stats.groups.length)}{stats.groupsTruncated ? "+" : ""} 个模型{extra ? "，展示 Token 最高的前 12 项" : ""} · 点击模型查看明细</p></div>
      <div className="usage-segmented" role="group" aria-label="模型排序">
        <Button size="xs" variant="ghost" aria-pressed={sort === "tokens"} onPress={() => setSort("tokens")}>按 Token</Button>
        <Button size="xs" variant="ghost" aria-pressed={sort === "requests"} onPress={() => setSort("requests")}>按请求数</Button>
      </div>
    </div>
    {segments.length > 0 && <div className="usage-share-stack" aria-hidden="true" onPointerLeave={() => setHovered(null)}>
      {segments.map((slice) => <span
        key={slice.id}
        className={`usage-tone-${slice.tone}${hovered && hovered !== slice.id ? " is-dimmed" : ""}`}
        style={{ flexGrow: slice.share! }}
        title={`${slice.other ? "其他" : slice.key || "未知模型"} · ${formatUsagePercent(slice.share)}`}
        onPointerEnter={() => setHovered(slice.id)}
      />)}
    </div>}
    <table className="usage-model-table" aria-labelledby="usage-distribution-title">
      <thead><tr><th scope="col">模型</th><th scope="col" aria-sort={sort === "requests" ? "descending" : undefined}>请求数</th><th scope="col" aria-sort={sort === "tokens" ? "descending" : undefined}>Token</th><th scope="col">占比</th></tr></thead>
      <tbody onPointerLeave={() => setHovered(null)}>{rows.map((slice) => {
        const open = expanded === slice.id && slice.summary != null;
        const detailId = `usage-model-detail-${slice.rank}`;
        const name = slice.other ? "其他" : slice.key || "未知模型";
        return [
          <tr key={slice.id} className={`usage-model-row${open ? " is-open" : ""}${hovered === slice.id ? " is-hovered" : ""}`} onPointerEnter={() => setHovered(slice.id)}>
            <th scope="row">
              {slice.summary
                ? <button type="button" className="usage-model-name" aria-expanded={open} aria-controls={open ? detailId : undefined} onClick={() => setExpanded(open ? null : slice.id)}>
                  <IconChevronRight size={14} className="usage-model-chevron" aria-hidden="true" />
                  <i className={`usage-swatch usage-tone-${slice.tone}`} aria-hidden="true" />
                  <span>{name}</span>
                </button>
                : <span className="usage-model-name"><span className="usage-model-chevron" aria-hidden="true" /><i className={`usage-swatch usage-tone-${slice.tone}`} aria-hidden="true" /><span>{name}</span></span>}
            </th>
            <td><span className="usage-mobile-label">请求数</span>{formatUsageNumber(slice.requests)}</td>
            <td className="usage-model-tokens"><span className="usage-mobile-label">Token</span>{formatUsageNumber(slice.tokens)}</td>
            <td><span className="usage-mobile-label">占比</span><span className="usage-model-share"><span className="usage-share-track" aria-hidden="true"><span className={`usage-tone-${slice.tone}`} style={{ width: `${slice.share ?? 0}%` }} /></span><span>{formatUsagePercent(slice.share)}</span></span></td>
          </tr>,
          open && slice.summary ? <tr key={`${slice.id}:detail`} className="usage-model-detail" id={detailId}>
            <td colSpan={4}>
              <dl>{modelStats(slice.summary).map(({ label, value, hint }) => <div key={label}><dt>{label}</dt><dd>{value}</dd>{hint && <small>{hint}</small>}</div>)}</dl>
            </td>
          </tr> : null,
        ];
      })}</tbody>
    </table>
    {extra && <p className="usage-scope">其他包含前 12 项以外的所有模型{stats.groupsTruncated ? "，包括未单独返回的分组" : ""}。</p>}
  </section>;
}
