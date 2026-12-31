import assert from "node:assert/strict";
import test from "node:test";

import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";

const root = new URL("../", import.meta.url);
const [
  urlValidation,
  formatters,
  appUtils,
  runtimeStatusSnapshot,
  tokenUnits,
  runtimeStatusPresentation,
  overlayConstants,
] = await Promise.all([
  loadTypeScriptModule(new URL("src/urlValidation.ts", root)),
  loadTypeScriptModule(new URL("src/formatters.ts", root)),
  loadTypeScriptModule(new URL("src/appUtils.ts", root)),
  loadTypeScriptModule(new URL("src/runtimeStatusSnapshot.ts", root)),
  loadTypeScriptModule(new URL("src/tokenUnits.ts", root)),
  loadTypeScriptModule(new URL("src/runtimeStatusPresentation.ts", root)),
  loadTypeScriptModule(new URL("src/overlay.constants.ts", root)),
]);

test("token budgets convert between whole tokens and K text", () => {
  const { formatTokenK, parseTokenK } = tokenUnits;
  assert.equal(formatTokenK(128_000), "128");
  assert.equal(formatTokenK(128_500), "128.5");
  assert.equal(formatTokenK(1_024), "1.024");
  assert.equal(formatTokenK(1_000_000), "1000");
  assert.equal(parseTokenK("256"), 256_000);
  assert.equal(parseTokenK(" 1,000 "), 1_000_000);
  assert.equal(parseTokenK("0.5"), 500);
  assert.equal(parseTokenK("1K"), 1_000);
  assert.equal(parseTokenK("128k"), 128_000);
  for (const value of ["", "abc", "1e3", "1.2345", "-3", "K"]) {
    assert.equal(parseTokenK(value), undefined);
  }
});

test("outbound API URL validation rejects non-http schemes, credentials and blanks", () => {
  const { validateOutboundApiUrl } = urlValidation;
  assert.equal(validateOutboundApiUrl("https://api.example.com/v1"), "");
  assert.equal(validateOutboundApiUrl("http://127.0.0.1:8080/v1"), "");
  assert.match(validateOutboundApiUrl("   "), /请输入/);
  assert.match(validateOutboundApiUrl("ftp://example.com"), /HTTP\(S\)/);
  assert.match(validateOutboundApiUrl("https://user:pw@example.com"), /用户名或密码/);
  assert.match(validateOutboundApiUrl("not a url"), /格式无效/);
  assert.match(validateOutboundApiUrl("", "服务地址"), /服务地址/);
});

test("optional gateway addresses stay empty until a real HTTP URL is entered", () => {
  const { validateOptionalOutboundApiUrl } = urlValidation;
  assert.equal(validateOptionalOutboundApiUrl("  "), "");
  assert.equal(validateOptionalOutboundApiUrl("https://gateway.example/v1"), "");
  assert.match(validateOptionalOutboundApiUrl("not a url", "官方账号线路的网关地址"), /网关地址/);
  assert.match(validateOptionalOutboundApiUrl("https://user:pw@gateway.example/v1"), /用户名或密码/);
});

test("formatBytes picks a unit and one decimal below ten", () => {
  const { formatBytes } = formatters;
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(-5), "0 B");
  assert.equal(formatBytes(Number.NaN), "0 B");
  assert.equal(formatBytes(512), "512 B");
  assert.equal(formatBytes(1536), "1.5 KB");
  assert.equal(formatBytes(10 * 1024 * 1024), "10 MB");
  assert.equal(formatBytes(3 * 1024 ** 4), "3.0 TB");
  assert.equal(formatBytes(4096 * 1024 ** 4), "4096 TB");
});

test("formatTimestamp preserves local Chinese date formatting and invalid-value behavior", () => {
  const { formatTimestamp } = formatters;
  const reference = new Intl.DateTimeFormat("zh-CN", {
    year: "numeric", month: "2-digit", day: "2-digit",
    hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false,
  });
  for (const value of [0, -1, Date.UTC(2024, 1, 29), Date.UTC(2026, 8, 8, 23, 59, 59)]) {
    assert.equal(formatTimestamp(value), reference.format(new Date(value)));
  }
  for (const value of [NaN, Infinity, -Infinity]) assert.equal(formatTimestamp(value), "—");
  assert.throws(() => formatTimestamp(8.64e15 + 1), RangeError);
});

test("errorText unwraps Error messages and stringifies everything else", () => {
  const { errorText } = appUtils;
  assert.equal(errorText(new Error("boom")), "boom");
  assert.equal(errorText("plain"), "plain");
  assert.equal(errorText(42), "42");
});

test("reconcileRuntimeStatus keeps referential identity for unchanged nested sections", () => {
  const { reconcileRuntimeStatus } = runtimeStatusSnapshot;
  const current = {
    status: "ok",
    maintenance: { scanned: 1, items: [1, 2] },
    injectionScripts: [{ id: "a", state: "ready" }],
  };
  assert.equal(reconcileRuntimeStatus(current, structuredClone(current)), current);
  const rootOnly = reconcileRuntimeStatus(current, {
    ...structuredClone(current),
    status: "degraded",
  });
  assert.notEqual(rootOnly, current);
  assert.equal(rootOnly.maintenance, current.maintenance);
  assert.equal(rootOnly.injectionScripts, current.injectionScripts);
  const next = {
    ...structuredClone(current),
    status: "degraded",
    injectionScripts: [{ id: "a", state: "error" }],
  };
  const reconciled = reconcileRuntimeStatus(current, next);
  assert.notEqual(reconciled, current);
  assert.equal(reconciled.status, "degraded");
  assert.equal(reconciled.maintenance, current.maintenance, "equal nested object is reused");
  assert.notEqual(reconciled.injectionScripts, current.injectionScripts);
  assert.deepEqual(reconciled.injectionScripts, [{ id: "a", state: "error" }]);
  const changedMaintenance = reconcileRuntimeStatus(current, {
    ...structuredClone(current),
    maintenance: { scanned: 2, items: [1, 2] },
  });
  assert.notEqual(changedMaintenance.maintenance, current.maintenance);
});

test("summarizeInjectionScripts flags failed internal scripts without counting them as user-visible failures", () => {
  const failedSummary = runtimeStatusPresentation.summarizeInjectionScripts([
    {
      id: "windows-internal-failure",
      name: "Windows 内部保护",
      source: "builtin",
      visibility: "internal",
      status: "failed",
    },
  ]);
  assert.equal(failedSummary.internalInjectionError, true);
  assert.equal(failedSummary.failedInjectionScriptCount, 0);
});

test("buildEnabledOptimizationFeatures reports active Codey-managed Olem tools", () => {
  const [olemFeature] = runtimeStatusPresentation.buildEnabledOptimizationFeatures(
    { running: true, olemActive: true },
  );
  assert.equal(olemFeature.id, "olem-file-tools");
  assert.equal(olemFeature.name, "Olem 文件工具");
  assert.equal(
    olemFeature.detail,
    "Codey 已加载独立安装的 Olem",
  );
});

test("active local Olem reports the running version, independently of managed updates", () => {
  const [feature] = runtimeStatusPresentation.buildEnabledOptimizationFeatures(
    { running: true, olemActive: true, olemLocalActive: { version: "0.1.16" } },
  );
  assert.equal(feature.sourceLabel, "本地");
  assert.match(feature.detail, /本地 Olem v0\.1\.16/);
});

test("settings overlay z-index constants use the maximum 32-bit signed integer", () => {
  assert.equal(overlayConstants.SETTINGS_OVERLAY_Z_INDEX, 2_147_483_647);
  assert.equal(overlayConstants.SETTINGS_OVERLAY_Z_INDEX_CSS, "2147483647");
});

test("external Olem configuration is diagnostic information, not proof of registration", () => {
  const { buildEnabledOptimizationFeatures: show, olemDiagnostic } = runtimeStatusPresentation;
  const external = { userConfigured: true, externalOlem: true, externalServerEnabled: true, serverId: "my-olem", detectionFailed: false };
  const running = { running: true, olemActive: false };
  assert.deepEqual(show(running), []);
  assert.deepEqual(show({ running: false, olemActive: true }), []);
  assert.equal(show({ running: true, olemActive: true })[0].sourceLabel, "Codey");
  assert.equal(olemDiagnostic({ running: false }, external), null);
  assert.equal(olemDiagnostic({ running: true, olemActive: true }, external), null);
  for (const changes of [{}, { externalServerEnabled: false }, { externalHooks: true, serverId: undefined }, { projectName: "demo" }]) {
    const diagnostic = olemDiagnostic(running, { ...external, ...changes });
    assert.equal(diagnostic.warning, false);
    assert.match(diagnostic.text, /外部 Olem 配置.*无法确认/);
    if (changes.projectName) assert.match(diagnostic.text, /项目 demo/);
  }
  assert.equal(olemDiagnostic(running, { ...external, detectionFailed: true }), null);
  assert.equal(olemDiagnostic(running, { ...external, externalOlem: false }), null);
  const failure = olemDiagnostic({ ...running, olemStartupError: "本地 Olem 文件已更改" }, external);
  assert.equal(failure.warning, true);
  assert.match(failure.text, /本次启动.*未加载.*文件已更改/);
});

test("Olem setting distinguishes pending enable, pending disable and a blocked launch", () => {
  const details = runtimeStatusPresentation.olemSettingDetails;
  const ok = { available: true, detectionFailed: false, userConfigured: false, externalServerEnabled: false };
  assert.match(details(ok, true, false).description, /下次启动 Codex 时加载/);
  assert.match(details(ok, true, true).description, /本次已加载/);
  assert.match(details(ok, false, true).description, /下次启动 Codex 时关闭/);
  assert.equal(details(ok, false, false).blockedReason, "");
  assert.equal(details({ ...ok, available: false }, false, false).blockedReason, "");
  assert.match(details({ ...ok, available: false }, false, false).description, /启用时将下载并安装/);
  assert.match(details({ ...ok, unsupported: true }, false, false).blockedReason, /暂不支持/);
  assert.match(details({ ...ok, userConfigured: true }, false, false).description, /会话钩子/);
  assert.match(details({ ...ok, detectionFailed: true }, false, false).blockedReason, /无法读取/);
  const project = { ...ok, projectName: "demo", userConfigured: true };
  assert.match(details(project, false, false).blockedReason, /项目 demo 已配置 Olem 会话钩子/);
  assert.match(details({ ...project, serverId: "olem" }, true, true).description, /本次已加载.*项目 demo 已配置服务 olem/);
  assert.match(details({ ...project, detectionFailed: true }, true, false).blockedReason, /无法读取.*项目 demo/);
});
