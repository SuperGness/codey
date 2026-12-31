import assert from "node:assert/strict";
import test from "node:test";
import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";
import {
  autoStubModule,
  collectElements,
  createModuleGraph,
  elementProps,
  elementType,
  textContent,
} from "./helpers/jsx-tree.mjs";

const { usageQuery, usageSlices, usageCoverage, formatUsageNumber, observeUsageRequest, usageTrend, usageHeatmap } = await loadTypeScriptModule(new URL("../src/usageAnalysis.ts", import.meta.url));
const { formatUsageUtcMinute, formatUsageShortDate, formatCompactUsageNumber } = await loadTypeScriptModule(new URL("../src/usageFormatters.ts", import.meta.url));
const { usageTimelineView } = await loadTypeScriptModule(new URL("../src/usageTimelineView.ts", import.meta.url));
const group = (key, tokens, total = 1) => ({ key, totalTokensSum: tokens, total });
const bucket = (timestampUnixMs, totalTokensSum, total = 1) => ({ timestampUnixMs, totalTokensSum, total });

test("每日热力图遵循UTC边界、闰日与首尾部分日，不包含结束日", () => {
  const result = usageHeatmap({ fromUnixMs: Date.UTC(2024, 1, 28, 12), toUnixMs: Date.UTC(2024, 2, 2), dailyTrend: [] });
  assert.deepEqual(result.days.map((day) => new Date(day.timestampUnixMs).toISOString().slice(0, 10)), ["2024-02-28", "2024-02-29", "2024-03-01"]);
  assert.deepEqual(result.days.map((day) => day.partial), [true, false, false]);
  assert.equal(usageHeatmap({ fromUnixMs: Date.UTC(2024, 1, 28), toUnixMs: Date.UTC(2024, 1, 28, 1), dailyTrend: [] }).days[0].partial, true);
});

test("每日热力图区分无请求、全部未知、已知零与部分已知，并按可见年计算色阶", () => {
  const day = 86400000;
  const result = usageHeatmap({ fromUnixMs: 0, toUnixMs: 5 * day, dailyTrend: [
    { timestampUnixMs: day, total: 2, totalTokensSum: null, totalTokensKnownCount: 0 },
    { timestampUnixMs: 2 * day, total: 1, totalTokensSum: 0, totalTokensKnownCount: 1 },
    { timestampUnixMs: 3 * day, total: 2, totalTokensSum: 25, totalTokensKnownCount: 1 },
    { timestampUnixMs: 4 * day, total: 1, totalTokensSum: 100, totalTokensKnownCount: 1 },
  ] });
  assert.deepEqual(result.days.map((day) => day.level), ["empty", "unknown", "zero", "1", "4"]);
  assert.equal(result.days[3].totalTokensKnownCount, 1);
  assert.equal(result.peak, 100);
  assert.equal(usageHeatmap({ fromUnixMs: 0, toUnixMs: day, dailyTrend: [{ timestampUnixMs: 0, total: 1, totalTokensSum: null, totalTokensKnownCount: 0 }] }).peak, null);
});

test("全历史按年限制最多366天，UTC跨年与无每日合同不伪造数据", () => {
  const stats = { fromUnixMs: Date.UTC(2023, 11, 31, 20), toUnixMs: Date.UTC(2025, 0, 1), dailyTrend: [] };
  const result = usageHeatmap(stats);
  assert.deepEqual(result.years, [2024, 2023]);
  assert.equal(result.days.length, 366);
  assert.equal(usageHeatmap(stats, 2023).days.length, 1);
  assert.equal(usageHeatmap(stats, 2020).year, 2024);
  assert.equal(usageHeatmap({ ...stats, dailyTrend: undefined }).available, false);
  assert.equal(usageHeatmap(stats).available, true);
  assert.equal(usageHeatmap({ ...stats, toUnixMs: stats.fromUnixMs }).days.length, 0);
  assert.equal(usageHeatmap({ ...stats, fromUnixMs: NaN }).available, false);
  const shortCrossYear = usageHeatmap({ fromUnixMs: Date.UTC(2023, 11, 28, 12), toUnixMs: Date.UTC(2024, 0, 4, 12), dailyTrend: [] });
  assert.equal(shortCrossYear.days.length, 8);
  assert.equal(shortCrossYear.years.length, 1);
  assert.equal(new Date(shortCrossYear.days[0].timestampUnixMs).getUTCFullYear(), 2023);
});

test("各时间范围固定按模型与Token排序；全部历史不传时间或游标限制", () => {
  assert.deepEqual(usageQuery("all"), { groupBy: "model", groupSort: "tokens", includeDailyTrend: true, allTime: true });
  assert.deepEqual(usageQuery({ fromUnixMs: 123, toUnixMs: 456 }), { groupBy: "model", groupSort: "tokens", includeDailyTrend: true, fromUnixMs: 123, toUnixMs: 456 });
});

test("前12组按Token排序，其他包含后端截断残量且不改变输入", () => {
  const groups = Array.from({ length: 50 }, (_, index) => group(`model-${index}`, index + 1));
  const original = structuredClone(groups);
  const slices = usageSlices({ groups, totalTokensSum: 2000, total: 75, groupsTruncated: true });
  assert.equal(slices.length, 13);
  assert.equal(slices[0].key, "model-49");
  assert.equal(slices.at(-1).other, true);
  assert.equal(slices.at(-1).requests, 63);
  assert.equal(slices.reduce((sum, slice) => sum + slice.tokens, 0), 2000);
  assert.deepEqual(groups, original);
});

test("未上报不是零，未知的其他组不伪造为零；已知零仍保留", () => {
  const groups = Array.from({ length: 13 }, (_, index) => group(`m${index}`, null));
  assert.ok(usageSlices({ groups, totalTokensSum: null, total: 13, groupsTruncated: false }).every((slice) => slice.tokens === null));
  assert.equal(usageSlices({ groups: [group("zero", 0)], totalTokensSum: 0, total: 1, groupsTruncated: false })[0].tokens, 0);
  assert.equal(formatUsageNumber(null), "—");
  assert.equal(formatUsageNumber(NaN), "—");
  assert.equal(formatUsageNumber(0), "0");
  assert.equal(usageCoverage(0, 0), "—");
  assert.equal(usageCoverage(4, 3), "75.0%");
});

test("切换范围清空旧状态，过期成功与失败均不覆盖新结果", async () => {
  let resolveOld;
  const old = new Promise((resolve) => { resolveOld = resolve; });
  const events = [];
  const cancel = observeUsageRequest(() => old, (state) => events.push(state));
  assert.deepEqual(events[0], { loading: true, data: null, error: "" });
  cancel();
  observeUsageRequest(() => Promise.resolve({ total: 30 }), (state) => events.push(state));
  await new Promise(setImmediate);
  resolveOld({ total: 7 });
  await new Promise(setImmediate);
  assert.equal(events.at(-1).data.total, 30);
  assert.equal(events.length, 3);
  const ignored = [];
  const stop = observeUsageRequest(() => Promise.reject(new Error("旧错误")), (state) => ignored.push(state));
  stop();
  await new Promise(setImmediate);
  assert.equal(ignored.length, 1);
});

test("趋势按真实时间定位并裁剪首尾分桶，不重叠或超出范围", () => {
  const result = usageTrend({ fromUnixMs: 50, toUnixMs: 250, bucketMs: 100,
    trend: [0, 100, 200, 300].map((timestampUnixMs) => ({ timestampUnixMs, totalTokensSum: 10 })) });
  assert.equal(result.peak, 10);
  assert.deepEqual(result.bars.map(({ x, width, height }) => ({ x, width, height })), [
    { x: 0, width: 199, height: 128 }, { x: 200, width: 399, height: 128 }, { x: 600, width: 199, height: 128 },
  ]);
});

test("趋势峰值区分未上报与已知零，空数据和无效区间安全返回", () => {
  const input = { fromUnixMs: 0, toUnixMs: 100, bucketMs: 100, trend: [{ timestampUnixMs: 0, totalTokensSum: null }] };
  assert.equal(usageTrend(input).peak, null);
  assert.equal(usageTrend({ ...input, trend: [{ timestampUnixMs: 0, totalTokensSum: 0 }] }).peak, 0);
  assert.deepEqual(usageTrend({ ...input, trend: [] }), { peak: null, bars: [] });
  assert.deepEqual(usageTrend({ ...input, toUnixMs: 0 }), { peak: null, bars: [] });
  assert.deepEqual(usageTrend({ ...input, bucketMs: 0 }), { peak: null, bars: [] });
});

test("趋势把未上报用量的分桶标记为 unknown，不画成零用量", () => {
  const result = usageTrend({
    fromUnixMs: 0, toUnixMs: 300, bucketMs: 100,
    trend: [
      { timestampUnixMs: 0, total: 1, totalTokensSum: 10 },
      { timestampUnixMs: 100, total: 3, totalTokensSum: null },
      { timestampUnixMs: 200, total: 2, totalTokensSum: 0 },
    ],
  });
  assert.equal(result.peak, 10, "峰值只按已知值计算");
  assert.deepEqual(
    result.bars.map(({ tokensUnknown, height }) => ({ tokensUnknown, height })),
    [
      { tokensUnknown: false, height: 128 },
      { tokensUnknown: true, height: 0 },
      { tokensUnknown: false, height: 0 },
    ],
    "有请求但未上报用量的分桶必须带 unknown 标记，与已知零用量区分",
  );
});

test("同步异常与后端失败终止loading且可重新加载；不可查询保留reason", async () => {
  const events = [];
  observeUsageRequest(() => { throw new Error("统计失败"); }, (state) => events.push(state));
  await new Promise(setImmediate);
  assert.deepEqual(events.at(-1), { loading: false, data: null, error: "统计失败" });
  observeUsageRequest(() => Promise.resolve({ queryable: false, reason: "ndjson_not_queryable" }), (state) => events.push(state));
  await new Promise(setImmediate);
  assert.equal(events.at(-1).data.reason, "ndjson_not_queryable");
  assert.equal(events.at(-1).loading, false);
});

// 渲染层：未知用量的分桶必须与零用量区分，用低矮虚线柱加明确文案呈现。
const panelHooks = { effects: [], hooks: [], cursor: 0 };
const panelReact = {
  useMemo(factory) { return factory(); },
  useState(initial) {
    const index = panelHooks.cursor++;
    if (!(index in panelHooks.hooks))
      panelHooks.hooks[index] = typeof initial === "function" ? initial() : initial;
    return [panelHooks.hooks[index], (next) => {
      panelHooks.hooks[index] = typeof next === "function" ? next(panelHooks.hooks[index]) : next;
    }];
  },
  useRef(initial) {
    const index = panelHooks.cursor++;
    if (!(index in panelHooks.hooks)) panelHooks.hooks[index] = { current: initial };
    return panelHooks.hooks[index];
  },
  useCallback(callback) { return callback; },
  useEffect(effect, deps) {
    const index = panelHooks.cursor++;
    const previous = panelHooks.hooks[index];
    if (previous && deps.every((value, i) => Object.is(value, previous.deps[i]))) return;
    panelHooks.effects.push(() => { previous?.cleanup?.(); panelHooks.hooks[index] = { deps, cleanup: effect() }; });
  },
};

const panelStats = {
  queryable: true, fromUnixMs: 0, toUnixMs: 300, bucketMs: 100, total: 6,
  succeededCount: 6, failedCount: 0, incompleteCount: 0, cancelledCount: 0, successRate: 1,
  avgDuration: null, avgTtft: null, avgRouterPreUpstream: null, avgUpstreamHeader: null,
  avgUpstreamFirstByte: null, avgDownstreamFirstContent: null, avgQueueDelay: null,
  inputTokensSum: null, outputTokensSum: null, totalTokensSum: 10, cachedTokensSum: null,
  usageReportedCount: 1, totalTokensKnownCount: 1, groupsTruncated: false,
  groups: [{ ...group("gpt-5", 10, 1) }], dailyTrend: [], recordingHealth: null,
  trend: [0, 100, 200].map((timestampUnixMs, index) => ({
    timestampUnixMs, total: index + 1,
    totalTokensSum: [10, null, 0][index],
    avgDuration: null, avgTtft: null, avgDownstreamFirstContent: null,
  })),
};

const uiStubs = autoStubModule("ui");
const timelineGraph = createModuleGraph(new URL("../src/UsageTimeline.tsx", import.meta.url), {
  autoStub: true,
  stubs: { react: panelReact, "./components/ui": uiStubs },
});
const panelGraph = createModuleGraph(new URL("../src/UsageAnalysisPanel.tsx", import.meta.url), {
  autoStub: true,
  stubs: {
    react: panelReact,
    "./api": { invoke: async () => panelStats },
    "./appUtils": { withTimeout: (promise) => promise },
    "./components/ui": uiStubs,
    "./UsageHeatmap": autoStubModule("heatmap"),
    "./UsageTimeline": timelineGraph.exports,
  },
});

const dateFilterGraph = createModuleGraph(new URL("../src/UsageDateFilter.tsx", import.meta.url), {
  autoStub: true,
  stubs: { "./components/ui": uiStubs },
});

test("快捷日期包含当天、支持跨月，全部历史不附带日期限制", () => {
  const { usagePresetDates, usageDatesQuery } = dateFilterGraph.exports;
  const current = "2024-03-02";
  for (const [preset, start] of [["today", "2024-03-02"], ["7d", "2024-02-25"], ["30d", "2024-02-02"], ["month", "2024-03-01"]]) {
    const range = usagePresetDates(preset, current);
    assert.equal(range.start, start);
    assert.equal(range.end, "2024-03-02");
  }
  assert.equal(usageDatesQuery(usagePresetDates("all", current)), "all");
});

test("日历查询包含结束日，按本地时区处理跨年和夏令时", () => {
  const { usageDatesQuery } = dateFilterGraph.exports;
  assert.deepEqual(usageDatesQuery({ start: "2024-12-31", end: "2025-01-01" }, "Asia/Shanghai"), {
    fromUnixMs: Date.parse("2024-12-30T16:00:00Z"), toUnixMs: Date.parse("2025-01-01T16:00:00Z"),
  });
  for (const [day, hours] of [["2024-03-10", 23], ["2024-11-03", 25]]) {
    const query = usageDatesQuery({ start: day, end: day }, "America/New_York");
    assert.equal(query.toUnixMs - query.fromUnixMs, hours * 60 * 60 * 1000);
  }
});

test("日历范围拒绝超过后端 366 天上限，全部历史仍可查询", () => {
  const { usageDatesWithinLimit, addIsoDays } = dateFilterGraph.exports;
  const start = "2024-01-01";
  assert.equal(usageDatesWithinLimit({ start, end: addIsoDays(start, 364) }), true);
  assert.equal(usageDatesWithinLimit({ start, end: addIsoDays(start, 366) }), false);
  assert.equal(usageDatesWithinLimit(null), true);
});

test("原生日期范围控件支持开始/结束日选择、自动约束与超限提示", () => {
  const changes = [];
  dateFilterGraph.reset();
  const tree = dateFilterGraph.exports.UsageDateFilter({
    value: { start: "2024-03-01", end: "2024-03-07" },
    onChange: (next) => changes.push(next),
  });
  const inputs = collectElements(tree, (element) => elementType(element) === "input" && elementProps(element).type === "date");
  assert.equal(inputs.length, 2);
  assert.equal(elementProps(inputs[0]).value, "2024-03-01");
  assert.equal(elementProps(inputs[1]).value, "2024-03-07");

  // 开始日晚于结束日时自动收窄结束日。
  elementProps(inputs[0]).onChange({ currentTarget: { value: "2024-03-10" } });
  assert.deepEqual(changes.at(-1), { start: "2024-03-10", end: "2024-03-10" });

  // 超过 366 天上限时拦截回调并展示错误提示。
  const countBefore = changes.length;
  elementProps(inputs[0]).onChange({ currentTarget: { value: "2020-01-01" } });
  assert.equal(changes.length, countBefore);
  dateFilterGraph.restart();
  const invalidTree = dateFilterGraph.exports.UsageDateFilter({
    value: { start: "2024-03-01", end: "2024-03-07" },
    onChange: (next) => changes.push(next),
  });
  assert.match(textContent(invalidTree), /单次最多选择 366 天/);
});

test("热力图使用原生按钮并支持悬停预览与点击保留", () => {
  const heatmapGraph = createModuleGraph(new URL("../src/UsageHeatmap.tsx", import.meta.url), {
    autoStub: true,
    stubs: { "./components/ui": uiStubs },
  });
  const day = 86_400_000;
  const stats = {
    fromUnixMs: 0,
    toUnixMs: 2 * day,
    dailyTrend: [{ timestampUnixMs: 0, total: 2, totalTokensSum: 120, totalTokensKnownCount: 2 }],
  };
  const render = () => {
    heatmapGraph.restart();
    return heatmapGraph.exports.UsageHeatmap({ stats });
  };
  let tree = render();
  const cells = (node) => collectElements(node, (element) => elementType(element) === "button" && /\busage-heatmap-cell\b/.test(elementProps(element).className ?? ""));
  assert.equal(cells(tree).length, 2);
  assert.equal(collectElements(tree, (element) => elementType(element) === uiStubs.Tooltip).length, 0);
  elementProps(cells(tree)[0]).onPointerEnter({ pointerType: "mouse" });
  tree = render();
  assert.match(textContent(tree), /120 Token/);
  elementProps(cells(tree)[0]).onClick();
  tree = render();
  assert.equal(elementProps(cells(tree)[0])["aria-pressed"], true);
});

test("用量趋势渲染把未上报的分桶画成虚线标记并标注用量未上报", async () => {
  panelHooks.cursor = 0;
  panelHooks.effects.length = 0;
  const props = { onBack: () => {} };
  panelGraph.exports.UsageAnalysisPanel(props);
  panelHooks.effects.splice(0).forEach((effect) => effect());
  await new Promise(setImmediate);

  const render = () => {
    panelHooks.cursor = 0;
    return panelGraph.exports.UsageAnalysisPanel(props);
  };
  let tree = render();
  const [barsButton] = collectElements(
    tree,
    (element) => elementType(element) === uiStubs.Button && textContent(element) === "直方图",
  );
  assert.ok(barsButton, "必须能切到直方图");
  elementProps(barsButton).onPress?.();
  tree = render();

  const [timeline] = collectElements(tree, (element) => elementType(element) === timelineGraph.exports.UsageTimeline);
  assert.ok(timeline, "直方图入口必须渲染交互时间轴");
  const chartTree = timelineGraph.exports.UsageTimeline(elementProps(timeline));
  const bars = collectElements(chartTree, (element) => elementType(element) === "button" && elementProps(element)["data-bucket-index"] != null);
  assert.equal(bars.length, 3);
  const [known, unknown, zero] = bars.map((bar) => ({
    className: elementProps(bar).className,
    title: elementProps(bar)["aria-label"],
  }));
  assert.match(known.title, /10 Token/);
  assert.match(unknown.className, /is-unknown/, "未上报分桶有独立的虚线状态");
  assert.match(unknown.title, /用量未上报/);
  assert.match(zero.className, /is-zero/, "已知零有独立标记");
  assert.match(zero.title, /0 Token/);
  assert.doesNotMatch(zero.title, /用量未上报/);
});

test("用量时间始终使用 UTC，跨年时显示年份并保留午夜格式", () => {
  const end = Date.UTC(2025, 0, 1);
  assert.equal(formatUsageUtcMinute(end - 60_000), "2024/12/31 23:59");
  assert.equal(formatUsageUtcMinute(end), "2025/01/01 00:00");
  assert.equal(formatUsageShortDate(end, true), "2025/01/01 00:00");
  assert.equal(formatUsageShortDate(end, false), "01/01 00:00");
});

test("图表刻度保留未知、已知零和紧凑数字的显示规则", () => {
  assert.equal(formatCompactUsageNumber(null), "—");
  assert.equal(formatCompactUsageNumber(0), "0");
  assert.equal(formatCompactUsageNumber(1234), "1.2K");
  assert.equal(formatCompactUsageNumber(1234567), "1.2M");
});

test("时间窗口按 UTC 分桶并裁剪首尾，不包括结束边界上的记录", () => {
  const view = usageTimelineView({ fromUnixMs: 50, toUnixMs: 300, bucketMs: 100, trend: [bucket(0, 5), bucket(100, 10), bucket(300, 99)] });
  assert.equal(view.count, 3);
  assert.deepEqual(view.windowAt(0, 3).buckets.map(({ start, end }) => [start, end]), [[50, 100], [100, 200], [200, 300]]);
  assert.equal(view.latestIndex, 1);
  assert.equal(view.peak, 10);
  assert.equal(view.peakIndex, 1);
});

test("未上报、已知零与未返回的无请求分桶保持不同状态", () => {
  const view = usageTimelineView({ fromUnixMs: 0, toUnixMs: 400, bucketMs: 100, trend: [bucket(100, null, 2), bucket(200, 0), bucket(300, 30, 4)] });
  assert.deepEqual(view.windowAt(0, 4).buckets.map(({ total, tokens }) => [total, tokens]), [[0, null], [2, null], [1, 0], [4, 30]]);
  assert.equal(view.peak, 30);
  assert.equal(usageTimelineView({ fromUnixMs: 0, toUnixMs: 100, bucketMs: 100, trend: [bucket(0, null)] }).peak, null);
  assert.equal(usageTimelineView({ fromUnixMs: 0, toUnixMs: 100, bucketMs: 100, trend: [bucket(0, 0)] }).peak, 0);
});

test("全未知时仍定位最近请求，并列峰值定位首个实际分桶", () => {
  const input = { fromUnixMs: 0, toUnixMs: 1000, bucketMs: 100 };
  const unknown = usageTimelineView({ ...input, trend: [bucket(200, null), bucket(700, null)] });
  assert.equal(unknown.latestIndex, 7);
  assert.equal(unknown.peakIndex, null);
  const tied = usageTimelineView({ ...input, trend: [bucket(700, 30), bucket(200, 30), bucket(500, 0)] });
  assert.equal(tied.peakIndex, 2);
  assert.equal(tied.peakCount, 2);
});

test("稀疏数据使用小窗口，窗口平移和越界选择始终限制在查询范围", () => {
  const view = usageTimelineView({ fromUnixMs: 0, toUnixMs: 10000, bucketMs: 100, trend: [bucket(9700, 50), bucket(9800, 10)] });
  assert.equal(view.focusLength, 8);
  assert.equal(view.windowAt(200, 8).offset, 92);
  assert.equal(view.windowAt(-10, 8).offset, 0);
  assert.equal(view.windowAt(200, 1000).length, 100);
  assert.equal(view.bucketAt(-100).start, 0);
  assert.equal(view.bucketAt(1000).end, 10000);
});

test("空查询不制造用量，无效时间范围安全返回", () => {
  const input = { fromUnixMs: 50, toUnixMs: 250, bucketMs: 100, trend: [] };
  const view = usageTimelineView(input);
  assert.equal(view.peak, null);
  assert.equal(view.peakIndex, null);
  assert.ok(view.windowAt(0, 24).buckets.every(({ total, tokens }) => total === 0 && tokens === null));
  assert.equal(usageTimelineView({ ...input, toUnixMs: 50 }), null);
  assert.equal(usageTimelineView({ ...input, bucketMs: 0 }), null);
  assert.equal(usageTimelineView({ ...input, fromUnixMs: NaN }), null);
  assert.equal(usageTimelineView({ ...input, fromUnixMs: Date.UTC(2024, 11, 31, 23), toUnixMs: Date.UTC(2025, 0, 1), bucketMs: 3600000 }).spansYears, true, "跨年结束边界也需显示年份");
  assert.equal(usageTimelineView({ ...input, fromUnixMs: Date.UTC(2024, 0, 1), toUnixMs: Date.UTC(2024, 11, 31), bucketMs: 86400000 }).spansYears, false);
});

test("鼠标悬停临时预览，点击固定时段，离开图表恢复固定选择", () => {
  const states = [];
  let cursor = 0;
  const graph = createModuleGraph(new URL("../src/UsageTimeline.tsx", import.meta.url), { autoStub: true, stubs: {
    react: { useMemo(factory) { return factory(); }, useState(initial) { const index = cursor++; if (!(index in states)) states[index] = initial; return [states[index], (value) => { states[index] = value; }]; }, useRef() { return { current: null }; } },
    "./components/ui": autoStubModule("ui"),
  } });
  const stats = { fromUnixMs: 0, toUnixMs: 400, bucketMs: 100, trend: [bucket(100, null), bucket(200, 0), bucket(300, 99)] };
  const render = () => { cursor = 0; return graph.exports.UsageTimeline({ stats }); };
  const buttons = (tree) => collectElements(tree, (element) => elementType(element) === "button" && elementProps(element)["data-bucket-index"] != null);
  let tree = render();
  assert.match(textContent(tree), /选中时段/);
  elementProps(buttons(tree)[1]).onPointerEnter({ pointerType: "mouse" });
  tree = render();
  assert.match(textContent(tree), /预览时段/);
  assert.equal(elementProps(buttons(tree)[3])["aria-pressed"], true, "悬停不改变固定选择");
  elementProps(buttons(tree)[2]).onClick();
  tree = render();
  const [plot] = collectElements(tree, (element) => elementProps(element).className === "usage-timeline-plot");
  elementProps(plot).onPointerLeave();
  tree = render();
  assert.equal(elementProps(buttons(tree)[2])["aria-pressed"], true);
  assert.match(textContent(tree), /已知用量为零/);
  assert.doesNotMatch(textContent(tree), /预览时段/);
});

test("时段平均用量只按已上报的请求计算", () => {
  const graph = createModuleGraph(new URL("../src/UsageTimeline.tsx", import.meta.url), { autoStub: true, stubs: { "./components/ui": autoStubModule("ui") } });
  const averageText = (trend) => {
    graph.restart();
    return textContent(graph.exports.UsageTimeline({ stats: { fromUnixMs: 0, toUnixMs: 100, bucketMs: 100, trend: [trend] } }));
  };
  const partial = { ...bucket(0, 30_000, 3), totalTokensKnownCount: 1 };
  assert.match(averageText(partial), /平均 30,000 Token\/次/, "未上报的请求不计入分母");
  assert.match(averageText({ ...partial, totalTokensKnownCount: 3 }), /平均 10,000 Token\/次/);
  assert.doesNotMatch(averageText({ ...bucket(0, null, 3), totalTokensKnownCount: 0 }), /Token\/次/);
});

test("模型用量可按请求数排序，展开后展示单个模型的明细且其他组不可展开", () => {
  const graph = createModuleGraph(new URL("../src/UsageModelBreakdown.tsx", import.meta.url), {
    autoStub: true,
    stubs: { "./components/ui": uiStubs },
  });
  const summary = (key, tokens, total) => ({ ...panelStats, key, totalTokensSum: tokens, total, totalTokensKnownCount: total, succeededCount: total, successRate: 100, inputTokensSum: tokens, outputTokensSum: 0, cachedTokensSum: null });
  const stats = { ...panelStats, total: 9, totalTokensSum: 300, groups: [summary("big", 200, 1), summary("busy", 100, 8)] };
  const render = () => { graph.restart(); return graph.exports.UsageModelBreakdown({ stats }); };
  const rowNames = (tree) => collectElements(tree, (element) => elementType(element) === "tr" && /usage-model-row/.test(elementProps(element).className ?? ""))
    .map((row) => textContent(row));
  let tree = render();
  assert.match(rowNames(tree)[0], /^big/);
  const [byRequests] = collectElements(tree, (element) => elementType(element) === uiStubs.Button && textContent(element) === "按请求数");
  elementProps(byRequests).onPress();
  tree = render();
  assert.match(rowNames(tree)[0], /^busy/);
  const [toggle] = collectElements(tree, (element) => elementType(element) === "button" && elementProps(element)["aria-expanded"] === false);
  elementProps(toggle).onClick();
  tree = render();
  assert.match(textContent(tree), /成功率/);
  assert.match(textContent(tree), /8 \/ 8 次成功/);
});

test("热力图选中有请求的日期后可跳转到直方图对应时段", () => {
  const heatmapGraph = createModuleGraph(new URL("../src/UsageHeatmap.tsx", import.meta.url), {
    autoStub: true,
    stubs: { "./components/ui": uiStubs },
  });
  const day = 86_400_000;
  const inspected = [];
  const stats = { fromUnixMs: 0, toUnixMs: 2 * day, dailyTrend: [{ timestampUnixMs: day, total: 1, totalTokensSum: 5, totalTokensKnownCount: 1 }] };
  const render = () => { heatmapGraph.restart(); return heatmapGraph.exports.UsageHeatmap({ stats, onInspect: (timestamp) => inspected.push(timestamp) }); };
  const cells = (node) => collectElements(node, (element) => elementType(element) === "button" && /\busage-heatmap-cell\b/.test(elementProps(element).className ?? ""));
  const inspectLinks = (node) => collectElements(node, (element) => elementType(element) === "button" && /在直方图中查看/.test(textContent(element)));
  let tree = render();
  elementProps(cells(tree)[0]).onClick();
  tree = render();
  assert.equal(inspectLinks(tree).length, 0, "无请求的日期不提供跳转");
  elementProps(cells(tree)[1]).onClick();
  tree = render();
  elementProps(inspectLinks(tree)[0]).onClick();
  assert.deepEqual(inspected, [day]);
});

test("时间图可从指定时间点开始定位", () => {
  const graph = createModuleGraph(new URL("../src/UsageTimeline.tsx", import.meta.url), { autoStub: true, stubs: { "./components/ui": autoStubModule("ui") } });
  const stats = { fromUnixMs: 0, toUnixMs: 1000, bucketMs: 100, trend: [bucket(200, 7), bucket(900, 3)] };
  const tree = graph.exports.UsageTimeline({ stats, focusTimestamp: 250 });
  const [pressed] = collectElements(tree, (element) => elementType(element) === "button" && elementProps(element)["aria-pressed"] === true);
  assert.equal(elementProps(pressed)["data-bucket-index"], 2);
});
