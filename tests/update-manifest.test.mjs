import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSync } from "node:child_process";
import test from "node:test";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("..", import.meta.url));
const manifestScript = fileURLToPath(new URL("../scripts/generate-update-manifest.mjs", import.meta.url));

const artifacts = [
  ["Codey-1.2.3-macos-arm64-unsigned.zip", "macos-arm64"],
  ["Codey-1.2.3-windows-x64-setup.exe", "windows-setup"],
];

test("generates a public update manifest with checksummed platform assets", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "codey-update-manifest-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const paths = [];
  for (const [fileName, contents] of artifacts) {
    const filePath = join(directory, fileName);
    await writeFile(filePath, contents);
    paths.push(filePath);
  }

  const output = join(directory, "latest.json");
  const result = spawnSync(
    process.execPath,
    [
      manifestScript,
      "--version", "1.2.3",
      "--tag", "v1.2.3",
      "--download-base-url", "https://updates.example.com/releases/v1.2.3",
      "--output", output,
      ...paths,
    ],
    { cwd: root, encoding: "utf8" },
  );

  assert.equal(result.status, 0, result.stderr);
  const manifest = JSON.parse(await readFile(output, "utf8"));
  assert.equal(manifest.schema_version, 1);
  assert.equal(manifest.version, "1.2.3");
  assert.equal(manifest.tag, "v1.2.3");
  assert.equal(manifest.assets.length, 2);

  const windowsInstaller = manifest.assets.find((asset) => asset.package_type === "nsis");
  assert.deepEqual(
    windowsInstaller,
    {
      platform: "windows",
      arch: "x64",
      package_type: "nsis",
      file_name: "Codey-1.2.3-windows-x64-setup.exe",
      url: "https://updates.example.com/releases/v1.2.3/Codey-1.2.3-windows-x64-setup.exe",
      sha256: createHash("sha256").update("windows-setup").digest("hex"),
      size: "windows-setup".length,
    },
  );
});

test("rejects a release whose tag does not match its version", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "codey-update-manifest-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const result = spawnSync(
    process.execPath,
    [
      manifestScript,
      "--version", "1.2.3",
      "--tag", "v1.2.4",
      "--download-base-url", "https://example.invalid/releases/download/v1.2.4",
      "--output", join(directory, "latest.json"),
      join(directory, "placeholder"),
    ],
    { cwd: root, encoding: "utf8" },
  );

  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /must match version/);
});

test("rejects non-HTTPS download URLs", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "codey-update-manifest-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const result = spawnSync(
    process.execPath,
    [
      manifestScript,
      "--version", "1.2.3",
      "--tag", "v1.2.3",
      "--download-base-url", "http://updates.example.com/releases/v1.2.3",
      "--output", join(directory, "latest.json"),
      join(directory, "placeholder"),
    ],
    { cwd: root, encoding: "utf8" },
  );

  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /must use HTTPS/);
});

test("rejects duplicate release asset basenames", async (t) => {
  const directory = await mkdtemp(join(tmpdir(), "codey-update-manifest-"));
  t.after(() => rm(directory, { recursive: true, force: true }));
  const duplicateName = artifacts[0][0];
  const result = spawnSync(
    process.execPath,
    [
      manifestScript,
      "--version", "1.2.3",
      "--tag", "v1.2.3",
      "--download-base-url", "https://updates.example.com/releases/v1.2.3",
      "--output", join(directory, "latest.json"),
      join(directory, "first", duplicateName),
      join(directory, "second", duplicateName),
      join(directory, artifacts[1][0]),
    ],
    { cwd: root, encoding: "utf8" },
  );

  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /Duplicate release asset name/);
});
