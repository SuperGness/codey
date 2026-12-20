// 分别测量模型选择器准备草稿和生成子代理选项，不包括网络、React 渲染和布局。
import assert from "node:assert/strict";
import { performance } from "node:perf_hooks";
import { createModuleGraph } from "../tests/helpers/jsx-tree.mjs";

const { buildSubagentModelOptions } = createModuleGraph(
  new URL("../src/subagentModels.ts", import.meta.url),
).exports;
const picker = createModuleGraph(new URL("../src/useModelSelection.ts", import.meta.url), {
  stubs: { "./subagentModels": { buildSubagentModelOptions: () => [] } },
});

for (const count of [50, 1000, 4000]) {
  const ids = Array.from({ length: count }, (_, i) => "vendor/model-" + i);
  const levels = ["low", "medium", "high", "xhigh"];
  const profile = { id: "route", name: "Relay", authMode: "apiKey" };
  const config = {
    localRouterEnabled: true,
    activeProfileId: profile.id,
    profiles: [profile],
    selectedModelsByProvider: { route: ids },
    declaredOfficialModelsByProvider: {},
    modelReasoningEffortsByProvider: {
      route: Object.fromEntries(ids.map(id => [id.toUpperCase(), [{ level: "high", value: "high" }]])),
    },
  };
  const state = {
    officialModels: [],
    officialModelIds: [],
    manualThirdPartyModels: [],
    upstreamModels: ids,
    thirdPartyModels: ids,
    thirdPartyModelMetadata: ids.map(slug => ({
      slug, autoSupportedReasoningEfforts: levels, supportedReasoningEfforts: levels,
    })),
  };
  const render = () => {
    picker.restart();
    return picker.exports.useModelSelection({ config, currentProvider: null });
  };
  const { openModelPicker } = render();
  const pick = () => openModelPicker(state, "", profile.id);
  const options = () => buildSubagentModelOptions(config, state, false);

  for (const [action, run] of Object.entries({ pick, options })) {
    const samples = [];
    let output;
    for (let i = 0; i < 6; i++) {
      const start = performance.now();
      output = run();
      if (i) samples.push(performance.now() - start);
    }
    const result = output
      ? output.map(item => [item.modelId, item.supportedReasoningEfforts])
      : Object.entries(render().draftReasoningEfforts).map(([id, list]) => [id, list.map(e => e.value)]);
    assert.deepEqual(result, ids.map(id => [id, ["high"]]));
    samples.sort((a, b) => a - b);
    console.log(JSON.stringify({ action, count, median_ms: samples[2], samples }));
  }
}
