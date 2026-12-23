import assert from "node:assert/strict";
import test from "node:test";

import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";
import {
  autoStubModule,
  collectElements,
  createComponentModule,
  elementProps,
  textContent,
} from "./helpers/jsx-tree.mjs";

const announcements = await loadTypeScriptModule(new URL("../src/pinnedAnnouncement.ts", import.meta.url));
const ui = autoStubModule("ui");
const icons = autoStubModule("icon");

function installStorage({ broken = false } = {}) {
  const values = new Map();
  const localStorage = {
    getItem: (key) => (values.has(key) ? values.get(key) : null),
    setItem: (key, value) => values.set(key, String(value)),
  };
  globalThis.window = broken
    ? Object.defineProperty({}, "localStorage", { get() { throw new Error("storage disabled"); } })
    : { localStorage };
  return values;
}

async function mountBanner(announcement, initialLaunchId) {
  const module = await createComponentModule(
    new URL("../src/PinnedAnnouncementBanner.tsx", import.meta.url),
    { stubs: { "./components/ui": ui, "@tabler/icons-react": icons } },
  );
  return (launchId = initialLaunchId) => {
    module.restart();
    return module.exports.PinnedAnnouncementBanner({ announcement, launchId });
  };
}

const closeButton = (tree) =>
  collectElements(tree, (element) => elementProps(element)["aria-label"] === "关闭公告，本次启动内不再提示")[0];

test("低于 26.1218 的 Codex 显示升级公告，达到或高于该版本及版本未知时不显示", () => {
  const { pinnedAnnouncementFor } = announcements;
  const notice = pinnedAnnouncementFor("26.601.21317");
  assert.equal(notice.id, "codex-upgrade-26.1218");
  assert.equal(notice.title, "建议升级 Codex");
  assert.match(notice.text, /当前版本 v26\.601\.21317 较旧/);
  assert.match(notice.text, /v26\.1218 或更高版本/);
  assert.match(pinnedAnnouncementFor(" v26.1214.99999 ").text, /当前版本 v26\.1214\.99999 较旧/);
  assert.ok(pinnedAnnouncementFor("0.4.0"));
  for (const version of ["26.1215.40051", "26.1217.99999"]) {
    assert.equal(pinnedAnnouncementFor(version).id, notice.id);
  }
  for (const version of ["26.1218", "26.1218.42203", "26.1219.1", "27.101.0", "v30.0.0-beta.1"]) {
    assert.equal(pinnedAnnouncementFor(version), null, version);
  }
  for (const version of [undefined, "", "   ", "未运行"]) {
    assert.equal(pinnedAnnouncementFor(version), null, String(version));
  }
});

test("关闭只在本次 Codey 启动内生效，Codex 重启后仍隐藏，Codey 重新启动后再次提示", async () => {
  const stored = installStorage();
  const notice = announcements.pinnedAnnouncementFor("26.601.21317");
  const render = await mountBanner(notice, "1001-1");
  const tree = render();
  assert.match(textContent(tree), /建议升级 Codex/);
  assert.match(textContent(tree), /v26\.601\.21317/);

  elementProps(closeButton(tree)).onClick();
  assert.equal(stored.get("codey.dismissedAnnouncement.codex-upgrade-26.1218"), "1001-1");
  assert.equal(render(), null);
  assert.equal((await mountBanner(notice, "1001-1"))(), null);

  assert.ok(render("2002-2"));
  assert.ok((await mountBanner(notice, "2002-2"))());
  assert.ok((await mountBanner({ ...notice, id: "next-announcement" }, "1001-1"))());
});

test("缺少启动标识或本地存储不可用时，关闭只对当前控制台生效", async () => {
  const stored = installStorage();
  const notice = announcements.pinnedAnnouncementFor("26.601.21317");
  const withoutLaunchId = await mountBanner(notice);
  elementProps(closeButton(withoutLaunchId())).onClick();
  assert.equal(withoutLaunchId(), null);
  assert.equal(stored.size, 0);
  assert.ok((await mountBanner(notice))());

  installStorage({ broken: true });
  const render = await mountBanner(notice, "1001-1");
  const tree = render();
  assert.ok(tree);
  elementProps(closeButton(tree)).onClick();
  assert.equal(render(), null);
});

test("无公告时不渲染任何内容", async () => {
  installStorage();
  assert.equal((await mountBanner(null))(), null);
});
