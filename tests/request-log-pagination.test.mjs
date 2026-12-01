import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import ts from "typescript";

const source = await readFile(new URL("../src/RequestLogDialog.tsx", import.meta.url), "utf8");
const tree = ts.createSourceFile("RequestLogDialog.tsx", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
let listEffectSource;
let statsEffectSource;
let paginationItemsSource;
let resolvePaginationSource;
const visit = (node) => {
  if (ts.isCallExpression(node) && node.expression.getText(tree) === "useEffect") {
    const text = node.getText(tree);
    if (text.includes('"query_route_request_logs"')) listEffectSource = text;
    if (text.includes('"query_route_request_log_stats"')) statsEffectSource = text;
  }
  if (ts.isFunctionDeclaration(node)) {
    if (node.name?.text === "paginationItems") paginationItemsSource = node.getText(tree);
    if (node.name?.text === "resolveRequestLogPagination") resolvePaginationSource = node.getText(tree);
  }
  ts.forEachChild(node, visit);
};
visit(tree);
assert.ok(listEffectSource);
assert.ok(statsEffectSource);
assert.ok(paginationItemsSource);
assert.ok(resolvePaginationSource);
const compiledListEffect = ts.transpileModule(listEffectSource, {}).outputText;
const compiledStatsEffect = ts.transpileModule(statsEffectSource, {}).outputText;
const compiledHelpers = ts.transpileModule(
  `${paginationItemsSource}\n${resolvePaginationSource}\nreturn { paginationItems, resolveRequestLogPagination };`,
  {},
).outputText;
const { resolveRequestLogPagination } = new Function(compiledHelpers)();

function createListHarness(invoke, statsInvoke = async () => ({ queryable: true, total: 10_000 })) {
  const state = {
    result: null,
    resultMeta: { scopeKey: null, exactTotal: false },
    loading: false,
    cursors: {},
    calls: [],
    stats: null,
    statsScopeKey: null,
    statsLoading: false,
    statsError: "",
    statsCalls: [],
    page: 1,
    pageSize: 20,
    pageJumpInput: "1",
    refreshRevision: 0,
    filters: { cursorMode: true, fromUnixMs: 100, toUnixMs: 2000, provider: "provider-a" },
    groupBy: "model",
  };
  let listDependencies;
  let listCleanup;
  let statsDependencies;
  let statsCleanup;
  const scopeKeyOf = () => `${JSON.stringify(state.filters)}:${state.refreshRevision}`;
  const runEffects = () => {
    const requestScopeKey = scopeKeyOf();
    const cursor = state.page === 1 ? null : state.cursors[state.page] ?? null;
    const listContext = {
      opened: true, validRange: true, refreshRevision: state.refreshRevision,
      filters: state.filters, requestScopeKey,
      page: state.page, pageSize: state.pageSize, cursor,
      requestRevision, listTask,
      setResult: (value) => { state.result = value; },
      setResultMeta: (value) => { state.resultMeta = value; },
      setLoading: (value) => { state.loading = value; },
      setCursors: (update) => { state.cursors = update(state.cursors); },
      setError: (message) => { if (message) assert.fail(message); }, errorText: String,
      invoke: async (command, args) => {
        assert.equal(command, "query_route_request_logs");
        state.calls.push(args);
        return invoke(args);
      },
      useEffect: (callback, nextDependencies) => {
        if (listDependencies && nextDependencies.every((value, index) => Object.is(value, listDependencies[index]))) return;
        listCleanup?.();
        listDependencies = nextDependencies;
        listCleanup = callback();
      },
    };
    const statsContext = {
      opened: true, validRange: true, refreshRevision: state.refreshRevision,
      filters: state.filters, requestScopeKey, groupBy: state.groupBy,
      statsTask,
      setStats: (value) => { state.stats = value; },
      setStatsScopeKey: (value) => { state.statsScopeKey = value; },
      setStatsLoading: (value) => { state.statsLoading = value; },
      setStatsError: (value) => { state.statsError = value; },
      errorText: (err) => (err instanceof Error ? err.message : String(err)),
      invoke: async (command, args) => {
        assert.equal(command, "query_route_request_log_stats");
        state.statsCalls.push(args);
        return statsInvoke(args);
      },
      useEffect: (callback, nextDependencies) => {
        if (statsDependencies && nextDependencies.every((value, index) => Object.is(value, statsDependencies[index]))) return;
        statsCleanup?.();
        statsDependencies = nextDependencies;
        statsCleanup = callback();
      },
    };
    new Function(...Object.keys(listContext), compiledListEffect)(...Object.values(listContext));
    new Function(...Object.keys(statsContext), compiledStatsEffect)(...Object.values(statsContext));
  };
  const requestRevision = { current: 0 };
  const listTask = { current: Promise.resolve() };
  const statsTask = { current: Promise.resolve() };
  const pagination = () => resolveRequestLogPagination({
    page: state.page,
    pageSize: state.pageSize,
    loading: state.loading,
    cursors: state.cursors,
    requestScopeKey: scopeKeyOf(),
    result: state.result,
    resultScopeKey: state.resultMeta.scopeKey,
    resultHasExactTotal: state.resultMeta.exactTotal,
    stats: state.stats,
    statsScopeKey: state.statsScopeKey,
    statsLoading: state.statsLoading,
    pageJumpInput: state.pageJumpInput,
  });
  return {
    state,
    listTask,
    statsTask,
    pagination,
    goToPage(nextPage) {
      if (!pagination().canNavigateToPage(nextPage)) return false;
      state.pageJumpInput = String(nextPage);
      state.page = nextPage;
      runEffects();
      return true;
    },
    setFilters(nextFilters) {
      state.filters = nextFilters;
      state.page = 1;
      state.pageJumpInput = "1";
      state.cursors = {};
      runEffects();
    },
    render(page) {
      state.page = page;
      runEffects();
      return listTask.current;
    },
  };
}

test("jumping to an unvisited page makes one page query and caches the next cursor", async () => {
  const nextCursor = { timestampUnixMs: 900, requestId: "page-419-last" };
  const harness = createListHarness(async ({ page }) => ({ items: [{ requestId: `page-${page}` }], nextCursor }));
  await harness.render(419);
  assert.deepEqual(harness.state.calls, [{
    cursorMode: false, fromUnixMs: 100, toUnixMs: 2000, provider: "provider-a",
    page: 419, pageSize: 20, cursor: null,
  }]);
  assert.equal(harness.state.result.items[0].requestId, "page-419");
  await harness.render(420);
  assert.equal(harness.state.calls[1].cursorMode, true);
  assert.deepEqual(harness.state.calls[1].cursor, nextCursor);
  assert.deepEqual(Object.keys(harness.state.cursors), ["420", "421"]);
});

test("consecutive jumps without cached cursors still reload, and the first page uses a null cursor", async () => {
  const harness = createListHarness(async ({ page }) => ({ items: [{ requestId: `page-${page}` }], nextCursor: null }));
  await harness.render(419);
  await harness.render(200);
  await harness.render(1);
  assert.deepEqual(harness.state.calls.map(({ page, cursorMode }) => [page, cursorMode]), [[419, false], [200, false], [1, true]]);
  assert.ok(harness.state.calls.every(({ cursor }) => cursor === null));
  assert.equal(harness.state.result.items[0].requestId, "page-1");
});

test("a superseded jump cannot overwrite the latest page or its cached cursor", async () => {
  let resolveOldPage;
  const harness = createListHarness(({ page }) => page === 419
    ? new Promise((resolve) => { resolveOldPage = resolve; })
    : Promise.resolve({ items: [{ requestId: `page-${page}` }], nextCursor: null }));
  const oldQuery = harness.render(419);
  await Promise.resolve();
  const latestQuery = harness.render(200);
  resolveOldPage({ items: [{ requestId: "stale" }], nextCursor: { timestampUnixMs: 100, requestId: "stale" } });
  await Promise.all([oldQuery, latestQuery]);
  assert.equal(harness.state.result.items[0].requestId, "page-200");
  assert.deepEqual(harness.state.cursors, {});
  assert.equal(harness.state.loading, false);
});

test("cursor pagination stays unlocked while stats are still loading", async () => {
  let resolveStats;
  const items = Array.from({ length: 20 }, (_, index) => ({ requestId: `req-${index}` }));
  const nextCursor = { timestampUnixMs: 1500, requestId: "req-19" };
  const harness = createListHarness(
    async ({ page, cursor }) => page === 1
      ? { status: "ok", queryable: true, total: 0, totalPages: 0, items, hasMore: true, nextCursor }
      : { status: "ok", queryable: true, total: 0, totalPages: 0, items: [{ requestId: `after-${cursor.requestId}` }], hasMore: false, nextCursor: null },
    () => new Promise((resolve) => { resolveStats = resolve; }),
  );
  await harness.render(1);
  const firstPage = harness.pagination();
  assert.equal(firstPage.knownTotal, null);
  assert.equal(firstPage.summaryText, "当前显示 1–20 条 · 第 1 页 · 统计中…");
  assert.doesNotMatch(firstPage.summaryText, /共 0 条|第 1 \/ 1 页/);
  assert.equal(firstPage.canGoPrevious, false);
  assert.equal(firstPage.canGoNext, true);
  assert.deepEqual(firstPage.pageEntries, [1, 2]);
  assert.equal(firstPage.canJumpToArbitraryPage, false);
  assert.equal(harness.goToPage(5), false);
  assert.equal(harness.goToPage(2), true);
  await harness.listTask.current;
  const secondPage = harness.pagination();
  assert.equal(secondPage.summaryText, "当前显示 21–21 条 · 第 2 页 · 统计中…");
  assert.equal(secondPage.canGoPrevious, true);
  assert.equal(secondPage.canGoNext, false);
  resolveStats({ queryable: true, total: 21 });
  await harness.statsTask.current;
  assert.equal(harness.pagination().knownTotal, 21);
  assert.equal(harness.pagination().summaryText, "共 21 条 · 当前显示 21–21 条 · 第 2 / 2 页");
});

test("stats failure with 20 items and a valid nextCursor allows cursor Next and Previous without arbitrary jump", async () => {
  const page1Items = Array.from({ length: 20 }, (_, index) => ({ requestId: `p1-${index}` }));
  const page2Items = Array.from({ length: 20 }, (_, index) => ({ requestId: `p2-${index}` }));
  const cursor2 = { timestampUnixMs: 1800, requestId: "p1-19" };
  const cursor3 = { timestampUnixMs: 1600, requestId: "p2-19" };
  const harness = createListHarness(
    async ({ page }) => page === 1
      ? { status: "ok", queryable: true, total: 0, totalPages: 0, items: page1Items, hasMore: true, nextCursor: cursor2 }
      : { status: "ok", queryable: true, total: 0, totalPages: 0, items: page2Items, hasMore: true, nextCursor: cursor3 },
    async () => { throw new Error("database busy"); },
  );
  await harness.render(1);
  await harness.statsTask.current;
  assert.equal(harness.state.statsError, "database busy");
  const p1 = harness.pagination();
  assert.equal(p1.knownTotal, null);
  assert.equal(p1.summaryText, "当前显示 1–20 条 · 第 1 页 · 总数暂不可用");
  assert.equal(p1.canGoNext, true);
  assert.equal(p1.canGoPrevious, false);
  assert.equal(p1.canJumpToArbitraryPage, false);
  harness.state.pageJumpInput = "3";
  assert.equal(harness.pagination().validJumpPage, false);
  assert.equal(harness.goToPage(10), false);

  assert.equal(harness.goToPage(2), true);
  await harness.listTask.current;
  assert.equal(harness.state.calls[1].cursorMode, true);
  assert.deepEqual(harness.state.calls[1].cursor, cursor2);
  const p2 = harness.pagination();
  assert.equal(p2.summaryText, "当前显示 21–40 条 · 第 2 页 · 总数暂不可用");
  assert.equal(p2.canGoPrevious, true);
  assert.equal(p2.canGoNext, true);
  assert.deepEqual(p2.pageEntries, [1, 2, 3]);

  assert.equal(harness.goToPage(1), true);
  await harness.listTask.current;
  assert.equal(harness.state.page, 1);
  assert.equal(harness.state.calls[2].cursorMode, true);
  assert.equal(harness.state.calls[2].cursor, null);
});

test("filter switch ignores stale previous stats total until the new filter stats resolve", async () => {
  let statsRound = 0;
  let resolveSecondStats;
  const pageItems = Array.from({ length: 20 }, (_, index) => ({ requestId: `b-${index}` }));
  const nextCursor = { timestampUnixMs: 1200, requestId: "b-19" };
  const harness = createListHarness(
    async ({ provider }) => provider === "provider-a"
      ? { status: "ok", queryable: true, total: 0, totalPages: 0, items: [], hasMore: false, nextCursor: null }
      : { status: "ok", queryable: true, total: 0, totalPages: 0, items: pageItems, hasMore: true, nextCursor },
    () => {
      statsRound += 1;
      if (statsRound === 1) return Promise.resolve({ queryable: true, total: 0 });
      return new Promise((resolve) => { resolveSecondStats = resolve; });
    },
  );
  await harness.render(1);
  await harness.statsTask.current;
  assert.equal(harness.pagination().knownTotal, 0);

  // 切到有 45 条日志的新筛选：旧筛选保留在 state 里的 stats.total === 0 不能锁死下一页。
  harness.setFilters({ cursorMode: true, fromUnixMs: 100, toUnixMs: 2000, provider: "provider-b" });
  assert.equal(harness.state.stats.total, 0);
  assert.equal(harness.pagination().knownTotal, null);
  await harness.listTask.current;

  const whileStatsPending = harness.pagination();
  assert.equal(whileStatsPending.knownTotal, null);
  assert.equal(whileStatsPending.summaryText, "当前显示 1–20 条 · 第 1 页 · 统计中…");
  assert.equal(whileStatsPending.canGoNext, true);
  assert.equal(whileStatsPending.canJumpToArbitraryPage, false);

  resolveSecondStats({ queryable: true, total: 45 });
  await harness.statsTask.current;
  const afterStatsResolved = harness.pagination();
  assert.equal(afterStatsResolved.knownTotal, 45);
  assert.equal(afterStatsResolved.totalPages, 3);
  assert.equal(afterStatsResolved.canJumpToArbitraryPage, true);
  assert.equal(afterStatsResolved.summaryText, "共 45 条 · 当前显示 1–20 条 · 第 1 / 3 页");
});

test("genuinely empty first page displays zero records even when stats fail", async () => {
  const harness = createListHarness(
    async () => ({ status: "ok", queryable: true, total: 0, totalPages: 0, items: [], hasMore: false, nextCursor: null }),
    async () => { throw new Error("stats unavailable"); },
  );
  await harness.render(1);
  await harness.statsTask.current;
  const empty = harness.pagination();
  assert.equal(empty.knownTotal, null);
  assert.equal(empty.genuinelyEmpty, true);
  assert.equal(empty.summaryText, "共 0 条");
  assert.equal(empty.canGoPrevious, false);
  assert.equal(empty.canGoNext, false);
  assert.deepEqual(empty.pageEntries, [1]);
  assert.equal(empty.canJumpToArbitraryPage, false);
});
