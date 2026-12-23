// 由 Rust 的 installed_renderer_assets 测试传入已筛选资源。只编译改写结果，不执行 Codex 源码。
import { createInterface } from "node:readline";
import { runInNewContext, SourceTextModule } from "node:vm";
import { loadStartupPatchTemplate } from "./startup-patch.mjs";

const script = await loadStartupPatchTemplate();
const rules = JSON.parse(script.split("/*codey-renderer-patch-rules*/")[1].split("/*end-codey-renderer-patch-rules*/")[0]);
const missing = new Set(rules);
// 多个补丁可能落在同一分包。仅检查该分包是否变化会漏掉前置条件已失效的补丁。
const markerPattern = /\/\*codey-[a-z0-9-]+\*\//g;
const markers = new Set(script.match(markerPattern));
markers.delete("/*codey-renderer-patch-rules*/");
const missingMarkers = new Set(markers);
const failures = [];
let asset;
const patch = runInNewContext(`${script};__codeyRendererPatchEntry`, {
  URL,
  __codeyPatchLog(record) {
    failures.push(`${asset}  ${JSON.parse(record).message}`);
  },
});
let candidates = 0, js = 0, css = 0;
for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
  const [name, source] = JSON.parse(line);
  asset = name;
  candidates++;
  const url = `app://-/assets/${name}`;
  const kind = name.endsWith(".css") ? "css" : "js";
  const result = patch(url, source);
  if (result === null) continue;
  for (const rule of missing) {
    if ((rule.kind ?? "js") === kind && rule.allOf.every((literal) => source.includes(literal))) {
      missing.delete(rule);
    }
  }
  if (kind === "js") {
    js++;
    for (const marker of result.match(markerPattern) ?? []) missingMarkers.delete(marker);
    try {
      new SourceTextModule(result, { identifier: name });
    } catch (error) {
      failures.push(`${name}  改写后语法错误  ${error.message}`);
    }
  } else {
    css++;
  }
  if (patch(url, result) !== null) failures.push(`${name}  重复执行时再次改写`);
}
for (const rule of missing) failures.push(`找不到改写目标  ${rule.allOf.join(" + ")}`);
for (const marker of missingMarkers) failures.push(`未生成补丁标记  ${marker}`);
console.log(`已检查 ${candidates} 个候选资源，改写 ${js} 个脚本和 ${css} 份样式，匹配 ${rules.length - missing.size}/${rules.length} 条筛选规则，生成 ${markers.size - missingMarkers.size}/${markers.size} 个补丁标记`);
if (failures.length) {
  console.error(failures.join("\n"));
  process.exitCode = 1;
}
