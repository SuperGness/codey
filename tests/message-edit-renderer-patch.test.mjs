import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";
import vm from "node:vm";

const patchSource = await readFile(
  new URL("../backend/src/renderer_asset_patch.js", import.meta.url),
  "utf8",
);
const assetUrl = "app://-/assets/async/509236.6d399853fc.js";
const marker = "/*codey-allow-unchanged-message-edit*/";

const editFixture = `function createEditState(){
  return function render(unchanged, locked = false, blocked = false, hasLatestTurn = true){
    const h = { blocksSend: blocked, isSendBlockedNow: () => false };
    const D = locked, M = unchanged, P = { hasLatestTurn };
    const L = () => false, R = () => true, N = () => unchanged;
    let U=h?.notice,j=D||M||h?.blocksSend===!0||!P.hasLatestTurn;
    let w=()=>!L()&&R()&&!N()&&!h?.isSendBlockedNow();
    return { disabled: j, canSubmit: w() };
  };
}
const editLabel = "codex.userMessage.sendEditedMessage";
const editAnchors = ["blocksSend", "isSendBlockedNow"];
`;

function createHarness() {
  const failures = [];
  const context = vm.createContext({
    URL,
    __codeyPatchLog: record => failures.push(JSON.parse(record)),
    console: { error() {} },
  });
  vm.runInContext(patchSource, context);
  return {
    context,
    failures,
    patch(source) {
      return context.__codeyRendererPatchEntry(assetUrl, source) ?? source;
    },
  };
}

test("unchanged historical messages keep the edit submit button enabled", () => {
  const h = createHarness();
  const patched = h.patch(editFixture);

  assert.equal(patched.split(marker).length - 1, 1);
  assert.doesNotMatch(patched, /j=D\|\|M\|\|h\?\.blocksSend===!0/);
  assert.doesNotMatch(patched, /w=\(\)=>!L\(\)&&R\(\)&&!N\(\)/);
  assert.doesNotMatch(patched, /isSendBlockedNow\(\);;/);
  assert.equal(h.patch(patched), patched);
  assert.deepEqual(h.failures, []);

  vm.runInContext(patched, h.context);
  const render = h.context.createEditState();
  assert.deepEqual(JSON.parse(JSON.stringify(render(true))), {
    disabled: false,
    canSubmit: true,
  });
  assert.deepEqual(JSON.parse(JSON.stringify(render(false))), {
    disabled: false,
    canSubmit: true,
  });
  assert.equal(render(true, true).disabled, true);
  assert.equal(render(true, false, true).disabled, true);
  assert.equal(render(true, false, false, false).disabled, true);
});

test("comma-expression edit submit stays syntactically valid", () => {
  const h = createHarness();
  const commaFixture = `function createCommaEditState(){
  return function render(unchanged, locked = false, blocked = false, hasLatestTurn = true){
    const h = { blocksSend: blocked, isSendBlockedNow: () => false };
    const D = locked, M = unchanged, P = { hasLatestTurn };
    const L = () => false, R = () => true, N = () => unchanged;
    const S = [];
    let w;
    let U=h?.notice,j=D||M||h?.blocksSend===!0||!P.hasLatestTurn;
    return S[18]!==R||S[19]!==L||S[20]!==N||S[21]!==h?(w=()=>!L()&&R()&&!N()&&!h?.isSendBlockedNow(),S[18]=R,S[19]=L,S[20]=N,S[21]=h,S[22]=w):w=S[22],{ disabled: j, canSubmit: w() };
  };
}
const editLabel = "codex.userMessage.sendEditedMessage";
const editAnchors = ["blocksSend", "isSendBlockedNow"];
`;
  const patched = h.patch(commaFixture);

  assert.equal(patched.split(marker).length - 1, 1);
  assert.doesNotMatch(patched, /isSendBlockedNow\(\);,/);
  assert.equal(h.patch(patched), patched);
  assert.deepEqual(h.failures, []);

  vm.runInContext(patched, h.context);
  const render = h.context.createCommaEditState();
  assert.deepEqual(JSON.parse(JSON.stringify(render(true))), {
    disabled: false,
    canSubmit: true,
  });
});

test("assets without both edit gates remain unchanged", () => {
  const h = createHarness();
  const drifted = editFixture.replaceAll("isSendBlockedNow", "sendBlockState");
  assert.equal(h.patch(drifted), drifted);
  assert.deepEqual(h.failures, []);
});

test("regex mismatch skips only edit submit patch, preserves earlier patches, and caches failure", () => {
  const h = createHarness();
  const combinedFixture = `const draft=x.memo(a.b,e=>({isManuallyChanged:!1,modelSettings:null,serviceTier:null}));
function renderDriftedEdit(unchanged){
  const h = { blocksSend: false, isSendBlockedNow: () => false };
  const D = false, M = unchanged, P = { hasLatestTurn: true };
  let U=h?.notice,j=D||M||h?.blocksSend===!0||!P.hasLatestTurn;
  return { disabled: j, editLabel: "codex.userMessage.sendEditedMessage" };
}
`;
  const patched = h.patch(combinedFixture);
  assert.equal(patched.includes("serviceTier:{value:`default`}"), true, "应保留同资源先前已应用的补丁");
  assert.equal(patched.includes(marker), false, "失配时不应写入编辑补丁标记");
  assert.equal(h.failures.length, 1);
  assert.equal(h.failures[0].operation, "renderer_patch:unchanged message edit submit");

  const repatched = h.patch(combinedFixture);
  assert.equal(repatched, patched);
  assert.equal(h.failures.length, 1, "同一源码失配应命中缓存，避免重复记录日志");
});

test("mismatched controllers between edit submit gates are rejected", () => {
  const h = createHarness();
  const mismatched = `function renderMismatch(){
  const h = { blocksSend: false, isSendBlockedNow: () => false };
  const other = { isSendBlockedNow: () => false };
  const D = false, M = true, P = { hasLatestTurn: true };
  const L = () => false, R = () => true, N = () => true;
  let U=h?.notice,j=D||M||h?.blocksSend===!0||!P.hasLatestTurn;
  let w=()=>!L()&&R()&&!N()&&!other?.isSendBlockedNow();
  return { disabled: j, canSubmit: w(), editLabel: "codex.userMessage.sendEditedMessage" };
}`;
  assert.equal(h.patch(mismatched), mismatched);
  assert.equal(h.failures.length, 1);
  assert.match(h.failures[0].message, /controllerMismatch/);
});

test("matching edit controllers too far apart report the gate distance", () => {
  const h = createHarness();
  const distant = editFixture.replace("let w=", " ".repeat(4001) + "let w=");
  assert.equal(h.patch(distant), distant);
  assert.equal(h.failures.length, 1);
  assert.match(h.failures[0].message, /controllerDistance:\d+>4000/);
  assert.doesNotMatch(h.failures[0].message, /controllerMismatch/);
});
