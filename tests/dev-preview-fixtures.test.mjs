import assert from "node:assert/strict";
import fs from "node:fs";
import ts from "typescript";
import { createModuleGraph } from "./helpers/jsx-tree.mjs";
import test from "node:test";
import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";

const sourceUrl = new URL("../src/dev/mockApi.ts", import.meta.url);
const source = fs.readFileSync(sourceUrl, "utf8");

test("GPT-6 preview matches the bundled model reasoning metadata", async () => {
  const { previewOfficialModels, previewUpstreamModels } = await loadTypeScriptModule(
    new URL("../src/dev/previewModels.ts", import.meta.url),
  );
  const { models } = JSON.parse(fs.readFileSync(
    new URL("../vendor/CodeyRuntime/assets/model-catalog-metadata.json", import.meta.url),
    "utf8",
  ));
  const astra = models.find((model) => model.slug === "gpt-6-astra");
  assert.ok(astra);
  assert.deepEqual(previewOfficialModels.find((model) => model.slug === astra.slug), {
    slug: astra.slug,
    displayName: astra.display_name,
    supportedReasoningEfforts: astra.supported_reasoning_levels.map((level) => level.effort),
    defaultReasoningEffort: astra.default_reasoning_level,
  });
  assert.ok(previewUpstreamModels.includes(astra.slug));
});

test("development preview fixtures cannot be mistaken for live credentials", () => {
  assert.match(source, /example\.invalid/);
  assert.match(source, /apiKey: "preview-route-primary-key"/);
  assert.match(source, /apiKey: "preview-route-backup-key"/);
  assert.match(source, /apiKey: "preview-prompt-optimization-key"/);
  assert.match(
    source,
    /kind: "telegram"[\s\S]*?botToken: ""[\s\S]*?botTokenConfigured: true/,
  );
  assert.match(source, /preview-chat-id/);
  assert.doesNotMatch(source, /\bsk-(?:proj-)?[A-Za-z0-9._-]+/);
  assert.doesNotMatch(source, /api\.(?:openai|anthropic)\.com/);
  assert.doesNotMatch(
    source,
    /open\.feishu\.cn\/open-apis\/bot\/v2\/hook\/[A-Za-z0-9-]+/,
  );
  assert.doesNotMatch(
    source,
    /qyapi\.weixin\.qq\.com\/cgi-bin\/webhook\/send\?key=[A-Za-z0-9-]+/,
  );
});

test("development preview follows the current runtime-status contract", () => {
  assert.match(source, /visibility: "internal"/);
  assert.match(source, /visibility: "feature"/);
  assert.match(
    source,
    /id: "renderer-controls"[\s\S]*?visibility: "internal"/,
  );
  assert.match(
    source,
    /subagentOptimizationActive: previewConfig\.subagentOptimization/,
  );
  assert.match(source, /notificationChannelsActive: activeNotificationChannelCount > 0/);
  assert.match(source, /activeNotificationChannelCount,/);
  assert.doesNotMatch(source, /command === "refresh_injection_status"/);
});

test("development preview exercises cross-route subagent model selection", () => {
  assert.match(
    source,
    /backup: \["claude-sonnet-4-5", "claude-opus-4-1"\]/,
  );
  assert.match(source, /model: "backup\/claude-sonnet-4-5"/);
});

function previewApi(context, search = "", log = () => {}) {
  const compiled = ts.transpileModule(source.replace("import.meta.env.DEV", "true"), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020 },
  }).outputText;
  const previewWindow = { location: { search } };
  const previous = globalThis.window;
  globalThis.window = previewWindow;
  context.after(() => { globalThis.window = previous; });
  new Function("require", "exports", "window", "console", "setTimeout", compiled)(
    (specifier) => specifier.endsWith(".json")
      ? JSON.parse(fs.readFileSync(new URL(specifier, sourceUrl), "utf8"))
      : createModuleGraph(new URL(specifier + ".ts", sourceUrl)).exports,
    {}, previewWindow, { log }, (callback) => callback(),
  );
  return previewWindow.__codeyInvokeApi;
}

test("Olem mock supports first install, update checks and failures without release pins", async context => {
  assert.doesNotMatch(source, /scripts\/olem-release\.json/);
  const invoke = previewApi(context, "?olem=missing");
  const before = await invoke("get_olem_status", {});
  assert.equal(before.available, false);
  const started = await invoke("install_olem", {});
  assert.equal(started.installing, true);
  let status = await invoke("get_olem_status", {});
  assert.equal(status.installing, true);
  status = await invoke("get_olem_status", {});
  assert.equal(status.available, true);
  assert.equal(status.version, "1.2.3");
  assert.equal(status.installing, false);
});

test("local Olem can be selected without a managed install and reused after restart", async context => {
  const invoke = previewApi(context, "?olem=missing&localOlem=1");
  const { config } = await invoke("load_codey_config", {});
  assert.equal(config.olemLocal, null);
  const { paths } = await invoke("discover_local_olem", {});
  assert.equal(paths.length, 1);
  const local = await invoke("verify_local_olem", { path: paths[0] });
  assert.equal(local.path, paths[0]);
  const saved = await invoke("save_codey_config", { config: { ...config, olemEnabled: true, olemLocal: local } });
  assert.equal(saved.restartRequired, true);
  assert.equal(saved.olemStatus.available, false);
  await invoke("restart_codey", {});
  const active = await invoke("runtime_status", {});
  assert.equal(active.olemActive, true);
  assert.deepEqual(active.olemLocalActive, local);
  const file = await invoke("pick_local_olem", {});
  assert.notEqual(file, local.path);
  const picked = await invoke("verify_local_olem", { path: file });
  const changed = await invoke("save_codey_config", { config: { ...saved.config, olemLocal: picked } });
  assert.equal(changed.restartRequired, true);
  assert.deepEqual((await invoke("runtime_status", {})).olemLocalActive, local);
});

test("local version hints include compatibility and checks do not select or install Olem", async context => {
  const invoke = previewApi(context, "?olem=missing&localOlem=multiple");
  const { paths, versions } = await invoke("discover_local_olem", {});
  assert.equal(versions[paths[0]].compatible, true);
  assert.equal(versions[paths[1]].compatible, false);
  assert.equal(versions[paths[2]], undefined);
  const checked = await invoke("check_local_olem_version", { path: paths[2] });
  assert.equal(checked.source, "checked");
  assert.equal(checked.compatible, true);
  assert.deepEqual((await invoke("discover_local_olem", {})).versions[paths[2]], checked);
  const { config, olemStatus } = await invoke("load_codey_config", {});
  assert.equal(config.olemLocal, null);
  assert.equal(config.olemEnabled, false);
  assert.equal(olemStatus.available, false);
});

test("Olem rescans follow the verified draft and reverting restores the original warning", async context => {
  const invoke = previewApi(context, "?olem=local-changed");
  const original = await invoke("discover_local_olem", {});
  assert.match(original.selectedError, /已更改/);
  const selected = await invoke("verify_local_olem", { path: original.selected.path });
  const draft = await invoke("discover_local_olem", { selected });
  assert.equal(draft.selectedError, null);
  assert.deepEqual(draft.selected, selected);
  assert.deepEqual(await invoke("discover_local_olem", {}), original);
});

test("a changed local Olem and external configuration require separate recovery steps", async context => {
  const invoke = previewApi(context, "?olem=local-changed&externalOlem");
  const { config, olemStatus } = await invoke("load_codey_config", {});
  const path = config.olemLocal.path;
  const runtime = () => invoke("runtime_status", {});
  assert.equal(olemStatus.externalOlem, true);
  assert.equal((await runtime()).restartRequired, false);
  assert.match((await runtime()).olemStartupError, /已更改/);
  assert.match((await invoke("discover_local_olem", {})).selectedError, /已更改/);
  await assert.rejects(invoke("verify_local_olem", { path }), /外部配置/);
  await invoke("unmanage_olem", {});
  await invoke("restart_codey", {});
  assert.equal((await runtime()).olemActive, false);
  assert.match((await runtime()).olemStartupError, /已更改/);
  const verified = await invoke("verify_local_olem", { path });
  assert.equal(verified.version, config.olemLocal.version);
  assert.notEqual(verified.sha256, config.olemLocal.sha256);
  const saved = await invoke("save_codey_config", { config: { ...config, olemLocal: verified } });
  assert.equal(saved.restartRequired, true);
  assert.equal((await runtime()).olemActive, false);
  await invoke("restart_codey", {});
  const ready = await runtime();
  assert.equal(ready.olemStartupError, null);
  assert.equal(ready.olemActive, true);
  assert.deepEqual(ready.olemLocalActive, verified);
});

test("managed updates resume after saving the source change without losing Olem gains", async context => {
  const invoke = previewApi(context, "?olem=local");
  const { config } = await invoke("load_codey_config", {});
  const gain = await invoke("query_olem_gain", {});
  await assert.rejects(invoke("check_olem_update", {}), /原安装渠道/);
  await assert.rejects(invoke("install_olem", { version: "1.2.3" }), /原安装渠道/);
  await invoke("save_codey_config", { config: { ...config, olemLocal: null } });
  assert.equal((await invoke("check_olem_update", {})).checking, true);
  assert.deepEqual((await invoke("runtime_status", {})).olemLocalActive, config.olemLocal);
  await invoke("restart_codey", {});
  assert.equal((await invoke("runtime_status", {})).olemLocalActive, null);
  assert.deepEqual(await invoke("query_olem_gain", {}), gain);
});

test("Olem mock reports an update and allows explicit version installation", async context => {
  const invoke = previewApi(context, "?olem=outdated");
  const check = await invoke("check_olem_update", {});
  assert.equal(check.checking, true);
  let status = await invoke("get_olem_status", {});
  assert.equal(status.checking, true);
  status = await invoke("get_olem_status", {});
  assert.equal(status.latestVersion, "1.2.3");
  const started = await invoke("install_olem", { version: status.latestVersion });
  assert.equal(started.installing, true);
  await invoke("get_olem_status", {});
  status = await invoke("get_olem_status", {});
  assert.equal(status.version, "1.2.3");
  assert.equal(status.latestVersion, undefined);
});

test("Olem preview reports local gains and supports empty, partial and failed reads", async context => {
  const { countOlemCalls, emptyOlemGainReason, estimateOlemGain } = await loadTypeScriptModule(new URL("../src/olemGain.ts", import.meta.url));
  const invoke = previewApi(context);
  const gain = await invoke("query_olem_gain", {});
  assert.deepEqual(estimateOlemGain(gain), { reads: 374909, logs: 871696, total: 1246605, cost: "$3.7398" });
  assert.equal(estimateOlemGain({ duplicateReadSavedBytes: 1, logSavedBytes: 1 }).cost, "< $0.0001");
  const query = mode => {
    window.location.search = `?olemGain=${mode}`;
    return invoke("query_olem_gain", {});
  };
  const empty = await query("empty");
  assert.equal(empty.eventCount, 0);
  assert.equal(estimateOlemGain(empty).cost, "$0.00");
  assert.equal(countOlemCalls(empty.toolCalls), 0);
  assert.equal(gain.toolCalls.exec, 24);
  assert.equal(countOlemCalls(gain.toolCalls), 574);
  const callsOnly = await query("calls-only");
  assert.equal(callsOnly.eventCount, 0);
  assert.equal(countOlemCalls(callsOnly.toolCalls), 574);
  assert.match(emptyOlemGainReason(callsOnly), /已有 Olem 调用/);
  assert.match(emptyOlemGainReason(await query("no-projects")), /未找到已信任/);
  const savingsOnly = await query("savings-only");
  assert.equal(countOlemCalls(savingsOnly.toolCalls), 0);
  assert.equal(estimateOlemGain(savingsOnly).total, 1246605);
  const noHistory = await query("no-history");
  assert.equal(noHistory.toolCalls, null);
  assert.equal(estimateOlemGain(noHistory).total, 1246605);
  assert.equal((await query("partial")).incomplete, true);
  const partialCalls = await query("partial-calls");
  assert.match(partialCalls.toolCallError, /缺少工作目录和会话目录/);
  assert.equal(countOlemCalls(partialCalls.toolCalls), 574);
  await assert.rejects(query("error"), /统计暂时不可用/);
});

test("preview plugin saves reject a second writer using the same revision", async context => {
  const logs = [];
  const invoke = previewApi(context, "?plugins=installed", (...args) => logs.push(args));
  const pluginId = (await invoke("list_codey_plugins", {})).plugins[0].id;
  const read = () => invoke("get_codey_plugin_config_file", { pluginId });
  const enable = (enabled) => invoke("set_codey_plugin_enabled", { pluginId, enabled });
  await enable(true);
  const { sha256 } = await read();
  const save = (content) => invoke("save_codey_plugin_config_file", { pluginId, content, expectedSha256: sha256 });
  const drafts = ['{"apiKey":"private-a"}', '{"apiKey":"private-b"}'];
  const results = await Promise.allSettled(drafts.map(save));
  assert.equal(results.filter(r => r.status === "fulfilled").length, 1);
  assert.equal(results.find(r => r.status === "fulfilled").value.plugins[0].restartRequired, false);
  assert.match(results.find(r => r.status === "rejected").reason.message, /修改/);
  assert.equal((await read()).content, drafts[results.findIndex(r => r.status === "fulfilled")]);
  assert.doesNotMatch(JSON.stringify(logs), /private-[ab]/);
  await assert.rejects(save('{"key":1,"key":2}'), /重复/);
  const pkg = await invoke("select_codey_plugin_package", {});
  const upgrade = await invoke("install_codey_plugin", { sha256: pkg.sha256 });
  assert.equal(upgrade.plugins[0].restartRequired, true);
  assert.notEqual(upgrade.plugins[0].activeVersion, upgrade.plugins[0].version);
  await enable(false);
  const reloaded = (await enable(true)).plugins[0];
  assert.equal(reloaded.activeVersion, reloaded.version);
  assert.equal(reloaded.restartRequired, false);
});

test("preview saving blank official long names survives derivation and missing short names fail without mutations", async context => {
  const invoke = previewApi(context);
  const loaded = await invoke("load_codey_config", {});
  const route = loaded.config.profiles.find((profile) => profile.officialAccountId === "acct_preview_1");
  const model = loaded.modelState.officialModelIds[0];
  const request = { routeId: route.id, accountId: route.officialAccountId, models: [model], routeShortName: "主官" };
  const settings = { routeName: "已有线路", baseUrl: "https://gateway.example.com/v1", upstreamProxy: "http://localhost:9000" };
  const configured = await invoke("save_official_route_models", { ...request, ...settings, enabled: false });
  assert.equal(configured.status, "ok");
  const patch = await invoke("save_official_route_models", { ...request, maxConcurrency: 2 });
  const current = patch.accounts.find((account) => account.id === route.officialAccountId);
  for (const [field, expected] of Object.entries(settings)) assert.equal(current[field], expected, field);
  assert.equal(patch.config.profiles.find((profile) => profile.id === route.id).enabled, false);
  assert.deepEqual(patch.config.selectedModelsByProvider[route.id], [model]);
  for (const invalid of [
    { ...request, accountId: "acct_preview_2" },
    { routeId: route.id, models: [model], routeName: "不能忽略" },
    { ...request, models: ["no-such-official-model"] },
  ]) {
    assert.equal((await invoke("save_official_route_models", invalid)).status, "failed");
  }
  assert.equal((await invoke("load_codey_config", {})).config.settingsRevision, patch.config.settingsRevision);
  const saved = await invoke("save_official_route_models", {
    routeId: route.id, models: [model], accountId: "acct_preview_1",
    routeName: " ", routeShortName: "主官", baseUrl: "", upstreamProxy: "", maxConcurrency: 3, enabled: true,
  });
  assert.equal(saved.status, "ok");
  assert.equal(saved.accounts.find((account) => account.id === "acct_preview_1").upstreamProxy, undefined);
  assert.equal(saved.accounts.find((account) => account.id === "acct_preview_1").baseUrl, undefined);
  assert.equal(saved.accounts.find((account) => account.id === "acct_preview_1").routeName, "");
  assert.equal(saved.config.profiles.find((profile) => profile.officialAccountId === "acct_preview_1").name, "");
  assert.equal(saved.accounts.find((account) => account.id === "acct_preview_1").maxConcurrency, 3);
  assert.equal(saved.config.profiles.find((profile) => profile.id === route.id).maxConcurrency, 3);
  const ignored = await invoke("save_official_route_models", {
    routeId: route.id, models: [model], reasoningEfforts: { [model]: [{ level: "high", value: "high" }] },
  });
  assert.equal(ignored.status, "failed");
  assert.match(ignored.message, /reasoningEfforts/);
  const modelSynced = await invoke("save_official_route_models", { routeId: route.id, models: [model] });
  assert.equal(modelSynced.config.profiles.find((profile) => profile.id === route.id).maxConcurrency, 3);
  for (const maxConcurrency of [-1, 1.5, 4294967296]) {
    const invalid = await invoke("save_official_route_models", {
      routeId: route.id, models: [model], accountId: "acct_preview_1",
      routeName: "不应保存", routeShortName: "主官", maxConcurrency,
    });
    assert.equal(invalid.status, "failed");
    assert.equal(saved.accounts.find((account) => account.id === "acct_preview_1").maxConcurrency, 3);
    assert.equal(saved.accounts.find((account) => account.id === "acct_preview_1").routeName, "");
  }
  const rejected = await invoke("save_official_route_models", {
    routeId: route.id, models: [model], accountId: "acct_preview_1",
    routeName: "不应保存", routeShortName: " ", baseUrl: "", upstreamProxy: "",
  });
  assert.equal(rejected.status, "failed");
  assert.equal(rejected.message, "请输入短名称");
  assert.equal(saved.accounts.find((account) => account.id === "acct_preview_1").routeName, "");
  const profiles = saved.config.profiles.map((profile) => profile.authMode === "apiKey" && profile.id === saved.config.profiles.find((candidate) => candidate.authMode === "apiKey").id
    ? { ...profile, name: "", shortName: "自" }
    : profile);
  const configSaved = await invoke("save_codey_config", { config: { ...saved.config, profiles } });
  assert.equal(configSaved.config.profiles.find((profile) => profile.shortName === "自").name, "");
  const invalidProfiles = profiles.map((profile) => profile.shortName === "自" ? { ...profile, shortName: "" } : profile);
  assert.equal((await invoke("save_codey_config", { config: { ...saved.config, profiles: invalidProfiles } })).message, "请输入短名称");
});

test("the Olem switch takes effect only at the next launch", async (context) => {
  const invoke = previewApi(context);
  const loaded = await invoke("load_codey_config", {});
  assert.equal(loaded.config.olemEnabled, false);
  let config = loaded.config;
  for (const enabled of [true, false]) {
    const saved = await invoke("save_codey_config", { config: { ...config, olemEnabled: enabled } });
    assert.equal(saved.restartRequired, true);
    assert.equal((await invoke("runtime_status", {})).olemActive, !enabled);
    await invoke("restart_codey", {});
    const status = await invoke("runtime_status", {});
    assert.equal(status.olemActive, enabled);
    assert.equal(status.restartRequired, false);
    config = saved.config;
  }
});

test("取消外部 Olem 纳管后的重启提示会保留到下次启动", async (context) => {
  const invoke = previewApi(context, "?olem=external");
  const { config } = await invoke("load_codey_config", {});
  assert.equal((await invoke("unmanage_olem", {})).restartRequired, true);
  assert.equal((await invoke("runtime_status", {})).restartRequired, true);
  assert.equal((await invoke("save_codey_config", { config })).restartRequired, true);
  await invoke("restart_codey", {});
  assert.equal((await invoke("runtime_status", {})).restartRequired, false);
});
