import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import ts from "typescript";
import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";
import { readSource } from "./helpers/read-source.mjs";

const { loadRequestLogModels } = await loadTypeScriptModule(new URL("../src/requestLogModels.ts", import.meta.url));
const { requestLogModelLabels: labelsFor, displayRequestLogModelName: display, requestLogRowModelNames: rowNames } = await loadTypeScriptModule(new URL("../src/requestLogModelLabels.ts", import.meta.url));
const catalog = (changes = {}) => ({
  profiles: [], selectedModelsByProvider: {}, upstreamModelsByProvider: {}, declaredOfficialModelsByProvider: {},
  modelAliasHistory: {}, ...changes,
});
const source = await readFile(new URL("../src/RequestLogDialog.tsx", import.meta.url), "utf8");
const tree = ts.createSourceFile("RequestLogDialog.tsx", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX);
let shouldLoadModelsSource;
const effects = [];
const visit = (node) => {
  if (ts.isVariableStatement(node) && node.getText(tree).includes("const shouldLoadModels =")) {
    shouldLoadModelsSource = node.getText(tree);
  }
  if (ts.isCallExpression(node) && node.expression.getText(tree) === "useEffect") {
    const text = node.getText(tree);
    if (text.includes("loadRequestLogModels") || text.includes('"query_route_request_log_stats"')) effects.push(text);
  }
  ts.forEachChild(node, visit);
};
visit(tree);
assert.ok(shouldLoadModelsSource);
assert.equal(effects.length, 2);
const compiledEffects = ts.transpileModule([shouldLoadModelsSource, ...effects].join(";\n"), {}).outputText;

function createEffectsHarness(invoke, initial = {}) {
  const state = {
    opened: true, validRange: true, fromUnixMs: 1, toUnixMs: 2000,
    provider: "provider-a", officialAccount: "account-a", refreshRevision: 0,
    modelsCatalogNeeded: false, model: "all",
    filters: { fromUnixMs: 1, toUnixMs: 2000 }, groupBy: "model",
    candidates: undefined, candidatesWrites: [], statistics: undefined, statsScopeKey: null,
    ...initial,
  };
  const modelsTask = { current: Promise.resolve() };
  const statsTask = { current: Promise.resolve() };
  const hookSlots = [];
  const render = (changes = {}) => {
    Object.assign(state, changes);
    let slot = 0;
    const requestScopeKey = `${JSON.stringify(state.filters)}:${state.refreshRevision}`;
    const context = {
      opened: state.opened, validRange: state.validRange,
      fromUnixMs: state.fromUnixMs, toUnixMs: state.toUnixMs,
      provider: state.provider, officialAccount: state.officialAccount,
      refreshRevision: state.refreshRevision,
      modelsCatalogNeeded: state.modelsCatalogNeeded, model: state.model,
      filters: state.filters, requestScopeKey, groupBy: state.groupBy,
      modelsTask, statsTask,
      useEffect: (callback, deps) => {
        const index = slot++;
        const prev = hookSlots[index];
        if (prev && deps.every((value, depIndex) => Object.is(value, prev.deps[depIndex]))) return;
        prev?.cleanup?.();
        hookSlots[index] = { deps, cleanup: callback() };
      },
      optionalFilter: (value) => value !== "all",
      loadRequestLogModels,
      setUsedModels: (value) => {
        state.candidates = value;
        state.candidatesWrites.push(value);
      },
      setStats: (value) => { state.statistics = value; },
      setStatsScopeKey: (value) => { state.statsScopeKey = value; },
      setStatsLoading: () => {}, setStatsError: () => {},
      setModelsError: (error) => { state.modelsError = error; },
      setError: (error) => assert.fail(error), errorText: String,
      invoke,
    };
    new Function(...Object.keys(context), compiledEffects)(...Object.values(context));
    return Promise.all([modelsTask.current, statsTask.current]);
  };
  return { state, render };
}

test("model and statistics effects load all candidates with only one statistics request", async () => {
  const calls = [];
  const harness = createEffectsHarness(async (command, args) => {
    calls.push({ command, args });
    if (command === "query_route_request_log_stats") return { queryable: true, total: 123, groups: [] };
    assert.equal(command, "query_route_request_log_models");
    assert.equal(args.provider, "provider-a");
    assert.equal(args.officialAccountId, "account-a");
    return args.afterModel
      ? { queryable: true, models: ["model-z"], nextCursor: null }
      : { queryable: true, models: ["model-a"], nextCursor: "model-a" };
  }, { modelsCatalogNeeded: true, model: "all" });
  await harness.render();
  assert.equal(calls.filter(({ command }) => command === "query_route_request_log_stats").length, 1);
  assert.equal(calls.filter(({ command }) => command === "query_route_request_log_models").length, 2);
  assert.deepEqual(harness.state.candidates, ["model-a", "model-z"]);
  assert.equal(harness.state.statistics.total, 123);
});

test("model catalog stays idle until the model filter is opened", async () => {
  const calls = [];
  const harness = createEffectsHarness(async (command) => {
    calls.push(command);
    if (command === "query_route_request_log_stats") return { queryable: true, total: 1, groups: [] };
    assert.fail(`unexpected command ${command}`);
  }, { provider: "all", officialAccount: "all", modelsCatalogNeeded: false, model: "all" });
  await harness.render();
  assert.deepEqual(calls, ["query_route_request_log_stats"]);
  assert.equal(harness.state.candidatesWrites.length, 0);
});

test("a failed model candidate query keeps the loaded request list usable", async () => {
  let failing = true;
  const harness = createEffectsHarness(async (command) => {
    if (command === "query_route_request_log_stats") return { queryable: true, total: 5, groups: [] };
    if (failing) throw "模型候选查询超时";
    return { queryable: true, models: ["model-a"], nextCursor: null };
  }, { modelsCatalogNeeded: true });

  // setError 会用整页错误替换已加载的列表，模型候选失败不能走到那里。
  await harness.render();
  assert.equal(harness.state.modelsError, "模型候选查询超时");
  assert.equal(harness.state.statistics.total, 5);

  failing = false;
  await harness.render({ refreshRevision: 1 });
  assert.equal(harness.state.modelsError, "");
  assert.deepEqual(harness.state.candidates, ["model-a"]);
});

test("switching model filter values does not clear or re-fetch model candidates, while scope changes reload", async () => {
  const modelCalls = [];
  const harness = createEffectsHarness(async (command, args) => {
    if (command === "query_route_request_log_stats") return { queryable: true, total: 5, groups: [] };
    assert.equal(command, "query_route_request_log_models");
    modelCalls.push(args);
    return { queryable: true, models: ["model-a", "model-b"], nextCursor: null };
  }, { provider: "provider-a", officialAccount: "account-a", modelsCatalogNeeded: false, model: "all" });

  // 初始懒加载未触发。
  await harness.render();
  assert.equal(modelCalls.length, 0);

  // all -> model-a（即便下拉未先打开）触发一次候选加载。
  await harness.render({ model: "model-a", filters: { fromUnixMs: 1, toUnixMs: 2000, model: "model-a" } });
  assert.equal(modelCalls.length, 1);
  assert.deepEqual(harness.state.candidates, ["model-a", "model-b"]);
  const writesAfterInitialLoad = harness.state.candidatesWrites.length;

  // model-a -> model-b 以及打开下拉后切回 all 均保持 shouldLoadModels === true，不清空或重拉。
  await harness.render({ modelsCatalogNeeded: true, model: "model-b", filters: { fromUnixMs: 1, toUnixMs: 2000, model: "model-b" } });
  await harness.render({ modelsCatalogNeeded: true, model: "all", filters: { fromUnixMs: 1, toUnixMs: 2000 } });
  assert.equal(modelCalls.length, 1);
  assert.equal(harness.state.candidatesWrites.length, writesAfterInitialLoad);
  assert.deepEqual(harness.state.candidates, ["model-a", "model-b"]);

  // 变更供应商、账号、时间范围或刷新修订时仍会重新加载模型候选。
  await harness.render({ provider: "provider-b" });
  assert.equal(modelCalls.length, 2);
  assert.equal(modelCalls.at(-1).provider, "provider-b");

  await harness.render({ officialAccount: "account-b" });
  assert.equal(modelCalls.length, 3);
  assert.equal(modelCalls.at(-1).officialAccountId, "account-b");

  await harness.render({ fromUnixMs: 500, toUnixMs: 3000 });
  assert.equal(modelCalls.length, 4);
  assert.equal(modelCalls.at(-1).fromUnixMs, 500);

  await harness.render({ refreshRevision: 1 });
  assert.equal(modelCalls.length, 5);
});

test("model candidates include low-frequency models beyond the statistics and page limits", async () => {
  const models = Array.from({ length: 251 }, (_, index) => `model-${String(index).padStart(3, "0")}`);
  const calls = [];
  const loaded = await loadRequestLogModels(async (cursor) => {
    calls.push(cursor);
    const start = cursor ? models.indexOf(cursor) + 1 : 0;
    const page = models.slice(start, start + 200);
    return { queryable: true, models: page, nextCursor: start + 200 < models.length ? page.at(-1) : null };
  }, () => true);
  assert.deepEqual(loaded, models);
  assert.deepEqual(calls, [undefined, "model-199"]);
});

test("closing or superseding a model query discards results and stops pagination", async () => {
  let active = true;
  let resolvePage;
  let calls = 0;
  const loading = loadRequestLogModels(() => {
    calls += 1;
    return new Promise((resolve) => { resolvePage = resolve; });
  }, () => active);
  active = false;
  resolvePage({ queryable: true, models: ["stale"], nextCursor: "stale" });
  assert.equal(await loading, null);
  assert.equal(calls, 1);
});

test("model query refuses non-advancing pagination instead of looping", async () => {
  await assert.rejects(loadRequestLogModels(async () => ({ queryable: true, models: ["same"], nextCursor: "same" }), () => true), /游标未前进/);
});

test("deleted routes retain trusted historical model labels, including legacy image records", () => {
  const labels = labelsFor(catalog({ modelAliasHistory: { "removed/gpt-image": "gpt-image" } }));
  assert.equal(display(" REMOVED/gpt-image ", labels), "gpt-image");
  assert.deepEqual(rowNames({ requestedModel: "removed/gpt-image", model: "removed/gpt-image" }, labels), {
    primaryModel: "gpt-image", sentDisplay: "gpt-image", returnedDisplay: "",
  });
  assert.equal(rowNames({ requestedModel: "removed/gpt-image" }, labels).primaryModel, "gpt-image");
});

test("complete current aliases outrank raw ids, and raw ids outrank historical aliases", () => {
  const labels = labelsFor(catalog({
    profiles: [{ id: "route" }],
    upstreamModelsByProvider: { route: ["org/model", "route/org/model"], other: ["old/org/model"] },
    modelAliasHistory: { "route/org/model": "wrong", "old/org/model": "wrong" },
  }));
  assert.equal(display("route/org/model", labels), "org/model");
  assert.equal(display("old/org/model", labels), "old/org/model");
  assert.equal(display("route/unknown", labels), "route/unknown");
  assert.equal(display("unknown/org/model", labels), "unknown/org/model");
});

test("resolved and returned slash-containing model ids are never decoded again", () => {
  const labels = labelsFor(catalog({
    profiles: [{ id: "route" }], upstreamModelsByProvider: { route: ["model"] },
    modelAliasHistory: { "old/model": "route/model", "route/model": "model" },
  }));
  assert.deepEqual(rowNames({ requestedModel: "old/model", model: "route/model", upstreamResponseModel: "route/model" }, labels), {
    primaryModel: "route/model", sentDisplay: "route/model", returnedDisplay: "route/model",
  });
  assert.equal(rowNames({ requestedModel: "", model: "route/model" }, labels).primaryModel, "route/model");
});

test("nested historical selectors resolve once and encoded current route ids are matched exactly", () => {
  const labels = labelsFor(catalog({
    profiles: [{ id: "local", sourceProviderId: "route /~" }],
    selectedModelsByProvider: { "route /~": ["org/model"] },
    modelAliasHistory: { "outer/inner/model": "inner/model", "inner/model": "model" },
  }));
  assert.equal(display("outer/inner/model", labels), "inner/model");
  assert.equal(display("ROUTE%20%2f%7e/org/model", labels), "org/model");
});

test("log controls retain raw filter values and diagnosis retains the requested selector", async () => {
  const viewer = await readSource("src/RequestLogDialog.tsx");
  assert.match(viewer, /label: displayRequestLogModelName\(value, modelLabels\), value/);
  assert.match(viewer, /optionalFilter\(model\) \? \{ model \}/);
  assert.match(viewer, /selectedItem\.requestedModel/);
});
