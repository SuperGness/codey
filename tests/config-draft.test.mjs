import assert from "node:assert/strict";
import test from "node:test";
import { loadTypeScriptModule } from "./helpers/load-typescript-module.mjs";

const {
  configsHaveSameDraftValues,
  normalizeStreamRetryStatusCodes,
  parseStreamRetryStatusCodes,
  reconcileConfigDraft,
} = await loadTypeScriptModule(new URL("../src/configDraft.ts", import.meta.url));

const baseline = () => ({
  settingsRevision: 1,
  streamMaxRetries: 2,
  streamRetryStatusCodes: [],
  routeRequestLog: { enabled: false, batchSize: 20 },
  activeProfileId: "official",
  profiles: [{ id: "official", officialAccount: true }, { id: "custom", name: "old" }],
});

test("stream retry status codes are validated, deduplicated and sorted", () => {
  assert.deepEqual(normalizeStreamRetryStatusCodes([503, 429, 429, 600, 399, 500]), [429, 500, 503]);
  assert.deepEqual(parseStreamRetryStatusCodes("").codes, []);
  assert.deepEqual(parseStreamRetryStatusCodes("599，429 400, 429"), { codes: [400, 429, 599], error: "" });
  assert.match(parseStreamRetryStatusCodes("399").error, /400/);
  assert.match(parseStreamRetryStatusCodes("600").error, /599/);
  assert.match(parseStreamRetryStatusCodes("42").error, /整数/);
  const tooMany = Array.from({ length: 33 }, (_, index) => String(400 + index)).join(" ");
  assert.match(parseStreamRetryStatusCodes(tooMany).error, /32/);
});

test("account refresh preserves the current draft and updates its saved baseline revision", () => {
  const base = baseline();
  const draft = structuredClone(base);
  draft.streamMaxRetries = 9;
  draft.routeRequestLog.enabled = true;
  draft.profiles[1].name = "edited";
  const incoming = baseline();
  incoming.settingsRevision = 2;
  incoming.routeRequestLog.batchSize = 40;
  incoming.profiles = incoming.profiles.slice(1);
  incoming.activeProfileId = "custom";
  const result = reconcileConfigDraft(base, draft, incoming);
  assert.equal(result.config.streamMaxRetries, 9);
  assert.deepEqual(result.config.routeRequestLog, { enabled: true, batchSize: 40 });
  assert.deepEqual(result.config.profiles, [{ id: "custom", name: "edited" }]);
  assert.equal(result.config.settingsRevision, 2);
  assert.equal(result.config.activeProfileId, "custom");
  assert.equal(result.dirty, true);
  assert.equal(incoming.profiles[0].name, "old");
});

test("an Olem source draft keeps its verified version and hash together during refresh", () => {
  const local = { path: "/a/olem", version: "0.1.16", sha256: "old" };
  const base = { ...baseline(), olemEnabled: true, olemLocal: local };
  const draft = { ...base, olemLocal: { ...local, path: "/b/olem" }, streamRetryStatusCodes: [429, 502] };
  const incoming = { ...base, settingsRevision: 2, olemEnabled: false,
    olemLocal: { ...local, version: "0.1.17", sha256: "updated" } };
  const result = reconcileConfigDraft(base, draft, incoming);
  assert.deepEqual(result.config.olemLocal, draft.olemLocal);
  assert.deepEqual(result.config.streamRetryStatusCodes, [429, 502]);
  assert.equal(result.config.olemEnabled, true);
  assert.equal(result.dirty, true);
  assert.deepEqual(reconcileConfigDraft(base, base, incoming).config, incoming);
});

test("unchanged drafts accept refreshes without becoming dirty and stale revisions are ignored", () => {
  const base = baseline();
  const incoming = { ...baseline(), settingsRevision: 2, streamMaxRetries: 4 };
  assert.deepEqual(reconcileConfigDraft(base, structuredClone(base), incoming), { config: incoming, dirty: false });
  assert.equal(reconcileConfigDraft(incoming, incoming, base), null);
});

test("locally added and removed custom routes survive account updates", () => {
  const base = baseline();
  const draft = { ...base, profiles: [base.profiles[0], { id: "new", name: "draft" }] };
  const incoming = { ...baseline(), settingsRevision: 2 };
  const result = reconcileConfigDraft(base, draft, incoming);
  assert.deepEqual(result.config.profiles.map((profile) => profile.id), ["official", "new"]);
  assert.equal(result.dirty, true);
});

test("draft comparison ignores revision and object key order but keeps route values significant", () => {
  const left = baseline();
  const right = structuredClone(left);
  right.settingsRevision = 9;
  right.routeRequestLog = {
    batchSize: right.routeRequestLog.batchSize,
    enabled: right.routeRequestLog.enabled,
  };
  assert.equal(configsHaveSameDraftValues(left, right), true);

  right.profiles = [{ id: "custom", name: "changed" }, right.profiles[0]];
  assert.equal(configsHaveSameDraftValues(left, right), false);
});

test("saved revision changes do not make an acknowledged submitted draft dirty", () => {
  const submitted = baseline();
  const incoming = structuredClone(submitted);
  incoming.settingsRevision = 2;
  const result = reconcileConfigDraft(submitted, submitted, incoming);
  assert.equal(result.dirty, false);
  assert.equal(result.config.settingsRevision, 2);
});
