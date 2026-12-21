import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { pinnedOlemAsset, prepareOlem, releaseAsset, unpackRelease } from "../scripts/olem.mjs";
import { developmentEnvironment } from "../scripts/dev.mjs";

const checksum = (bytes) => createHash("sha256").update(bytes).digest("hex");
const files = ["olem", "LICENSE", "THIRD_PARTY_NOTICES.md"];

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), "Codey 工具 "));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const output = join(root, "release");
  mkdirSync(output);
  return { root, output, profile: "release" };
}

test("the macOS and Windows releases match Olem v0.1.14 SHA256SUMS", () => {
  const mac = pinnedOlemAsset("darwin", "arm64");
  const win = pinnedOlemAsset("win32", "x64");
  assert.equal(mac.name, "olem-v0.1.14-aarch64-apple-darwin.tar.gz");
  assert.equal(mac.sha256, "c6c504030a7ae111a651135cafb2cf2f21a492692f8d6b21b74ee025533f0b1a");
  assert.equal(win.name, "olem-v0.1.14-x86_64-pc-windows-msvc.zip");
  assert.equal(win.sha256, "147bfd0db18c3c9f43ef52a7331be9e8366a86903f60af00b539f25db9a78d43");
});

test("Olem requires a pinned version, supported platform and SHA-256", () => {
  const hash = "AB".repeat(32);
  const mac = releaseAsset("1.2.3", hash, "darwin", "arm64");
  assert.equal(mac.sha256, hash.toLowerCase());
  assert.equal(mac.url, "https://github.com/SuperGness/olem/releases/download/v1.2.3/olem-v1.2.3-aarch64-apple-darwin.tar.gz");
  assert.equal(releaseAsset("1.2.3", hash, "win32", "x64").name, "olem-v1.2.3-x86_64-pc-windows-msvc.zip");
  assert.throws(() => releaseAsset("1.2.3", hash, "win32", "arm64"), /内置发布包/);
  for (const [version, digest] of [["latest", hash], ["v1.2.3", hash], ["1.2.3", ""], ["1.2.3", "x".repeat(64)]]) {
    assert.throws(() => releaseAsset(version, digest, "darwin", "arm64"), /CODEY_OLEM_SHA256/);
  }
});

test("release jobs cannot silently package local Olem source or stale files", async (t) => {
  const options = fixture(t);
  for (const env of [{ GITHUB_ACTIONS: "true" }, { CODEY_RELEASE_BUILD_ID: "a" }]) {
    await assert.rejects(prepareOlem({ ...options, env: { ...env, CODEY_OLEM_SOURCE: "." } }), /发布任务/);
    await assert.rejects(prepareOlem({ ...options, env: {
      ...env, CODEY_OLEM_VERSION: "0.1.12", CODEY_OLEM_SHA256: "ab".repeat(32),
    } }), /发布任务/);
  }
  assert.deepEqual(readdirSync(options.output), []);
});

test("Olem checks the archive before extraction and selects only the executable and notices", (t) => {
  const { root, output } = fixture(t);
  for (const file of [...files, "README.md"]) writeFileSync(join(root, file), file);
  const bytes = execFileSync("tar", ["-czf", "-", ...files, "README.md"], { cwd: root });
  const asset = releaseAsset("1.2.3", checksum(bytes), "darwin", "arm64");
  assert.throws(() => unpackRelease(asset, Buffer.concat([bytes, Buffer.of(0)]), output, files), /SHA-256/);
  assert.deepEqual(readdirSync(output), []);
  unpackRelease(asset, bytes, output, files);
  for (const file of files) assert.equal(readFileSync(join(output, file), "utf8"), file);
  assert.equal(existsSync(join(output, "README.md")), false);
});

test("Olem validates the actual executable before replacing an existing build", {
  skip: process.platform !== "darwin" || process.arch !== "arm64",
}, async (t) => {
  const options = fixture(t);
  const { root, output } = options;
  writeFileSync(join(root, "olem"), "#!/bin/sh\necho 'olem 1.2.3'\n");
  for (const file of files.slice(1)) writeFileSync(join(root, file), file);
  const bytes = execFileSync("tar", ["-czf", "-", ...files], { cwd: root });
  const env = { CODEY_OLEM_VERSION: "1.2.4", CODEY_OLEM_SHA256: checksum(bytes) };
  t.mock.method(globalThis, "fetch", async () => new Response(bytes));
  writeFileSync(join(output, "olem"), "previous");
  await assert.rejects(prepareOlem({ ...options, env }), /版本不符/);
  assert.equal(readFileSync(join(output, "olem"), "utf8"), "previous");
  assert.deepEqual(readdirSync(output), ["olem"]);
  env.CODEY_OLEM_VERSION = "1.2.3";
  assert.equal(await prepareOlem({ ...options, env }), "1.2.3");
  assert.equal(execFileSync(join(output, "olem"), ["--version"], { encoding: "utf8" }).trim(), "olem 1.2.3");
  for (const file of files.slice(1)) assert.equal(readFileSync(join(output, "licenses", "Olem", file), "utf8"), file);

  const offline = t.mock.method(globalThis, "fetch", assert.fail);
  const dev = { root, args: ["--target-dir", "其他 目录", "--profile=dev", "--", "--release"], env };
  const selected = join(root, "其他 目录", "debug");
  assert.equal((await developmentEnvironment(dev)).CODEY_OLEM_VERSION, "1.2.3");
  assert.equal(offline.mock.callCount(), 0);
  assert.deepEqual(readFileSync(join(selected, "olem")), readFileSync(join(root, "olem")));
  writeFileSync(join(selected, "olem"), "#!/bin/sh\necho 'olem 1.2.3'\n# different build\n");
  await developmentEnvironment(dev);
  assert.deepEqual(readFileSync(join(selected, "olem")), readFileSync(join(root, "olem")));
  const cache = join(root, "target", "olem-archives", env.CODEY_OLEM_SHA256);
  writeFileSync(cache, "damaged");
  const fetch = t.mock.method(globalThis, "fetch", async () => new Response(bytes));
  await developmentEnvironment(dev);
  assert.equal(fetch.mock.callCount(), 1);
  assert.equal(checksum(readFileSync(cache)), env.CODEY_OLEM_SHA256);
});
