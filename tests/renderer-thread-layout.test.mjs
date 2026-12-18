import assert from "node:assert/strict";
import test from "node:test";
import { runInNewContext } from "node:vm";
import { loadStartupPatchTemplate } from "./helpers/startup-patch.mjs";

const assetUrl = "app://-/assets/async/351160.58be23a06c.js";
const patchScript = await loadStartupPatchTemplate();
function install() {
  const logs = [];
  const patch = runInNewContext(`${patchScript};__codeyRendererPatchEntry`, {
    URL, __codeyPatchLog: (record) => logs.push(JSON.parse(record)),
  });
  return { logs, patch: (source) => patch(assetUrl, source) };
}

const scrollController = [
  'const metric="threadScroll.restore";',
  'function ed(e,t){let o=e.target,a=o?.closest("[data-content-search-unit-key]");return{element:o,routeBookmark:{scrollTop:e.scrollTop,message:a?{key:a.key,viewportOffsetPx:a.top}:null},viewportOffsetPx:o?.top}}',
  'function capture(rY,rM,tY,nE){let p=()=>{let e=nE();return e&&!tY?.hasSaved()||0===rY.clientHeight?null:{passage:e?null:ed(rY,rM)}};return p()}',
  'function restore(n,l){let t=n.scrollHeight-n.clientHeight;if(!n.contains(l.element)){let{message:r,scrollTop:o}=l.routeBookmark,a=r&&n.querySelector(r.key);if(null==a||null==r)return Math.max(0,t-o);l.element=a,l.viewportOffsetPx=r.viewportOffsetPx}return l.element.top-l.viewportOffsetPx}',
].join("");

function message(top, secondTop, secondText = "reading here") {
  const unit = { key: "answer", top };
  const paragraphs = ["first", secondText].map((textContent, i) => ({
    localName: "p", textContent, top: i ? secondTop : top, closest: () => unit,
  }));
  unit.getElementsByTagName = (tag) => tag === "p" ? paragraphs : [];
  return { unit, target: paragraphs[1] };
}

test("returning from a file or browser restores the same paragraph after reflow (#69033, #68054)", () => {
  const { logs, patch } = install();
  const patched = patch(scrollController);
  assert.ok(patched);
  assert.equal(patch(patched), null);
  assert.deepEqual(logs, []);
  const view = { ...message(-360, -12), scrollTop: 500, clientHeight: 240 };
  const remounted = message(-360, 88);
  function run(source) {
    const { capture, restore } = Function(`${source};return {capture,restore}`)();
    const { routeBookmark } = capture(view, 1, null, () => false).passage;
    const scroll = (unit) => restore({
      contains: () => false, querySelector: (key) => key === "answer" ? unit : null,
      scrollHeight: 1000, clientHeight: 200,
    }, { element: null, routeBookmark });
    return { routeBookmark, scroll, capture };
  }
  assert.equal(run(scrollController).scroll(remounted.unit), 0);
  const { routeBookmark, scroll, capture } = run(patched);
  assert.deepEqual(routeBookmark.message.codeyParagraph, { index: 1, length: 12, offset: -12 });
  assert.equal(scroll(remounted.unit), 100);
  assert.equal(scroll(message(-330, 88, "different text").unit), 30, "changed paragraph uses the message offset");
  assert.equal(scroll({ top: -350, getElementsByTagName: () => [] }), 10);
  assert.equal(scroll(null), 300, "a missing message still uses the saved scrollTop");
  assert.equal(capture(view, 1, null, () => true), null, "following the bottom needs no bookmark");
  assert.equal(capture({ ...view, clientHeight: 0 }, 1, null, () => false), null);
  assert.equal(capture({ ...view, target: null }, 1, null, () => false).passage.routeBookmark.message, null);
});

test("a partial match must not change either end of the reading bookmark", () => {
  for (const [from, to] of [["passage:e?", "other:e?"], ["l.element=a,", "l.other=a,"]]) {
    const { logs, patch } = install();
    assert.equal(patch(scrollController.replace(from, to)), null);
    assert.equal(logs.length, 1);
    assert.match(logs[0].message, /reading paragraph gate matched 0 times/);
  }
});
