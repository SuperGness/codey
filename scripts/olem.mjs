import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync, copyFileSync, lstatSync, mkdirSync, mkdtempSync, readFileSync,
  renameSync, rmSync, writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import release from "./olem-release.json" with { type: "json" };

const targets = {
  "darwin-arm64": ["aarch64-apple-darwin", "tar.gz"],
  "win32-x64": ["x86_64-pc-windows-msvc", "zip"],
};

const binary = process.platform === "win32" ? "olem.exe" : "olem";
const hostTarget = targets[`${process.platform}-${process.arch}`]?.[0];

function readOlemVersion(executable, expected) {
  const reported = execFileSync(executable, ["--version"], {
    encoding: "utf8", windowsHide: true, stdio: ["ignore", "pipe", "pipe"],
    timeout: 10_000, killSignal: "SIGKILL", maxBuffer: 4096,
  }).trim();
  const version = /^olem (\d+\.\d+\.\d+(?:-[\w.-]+)?)$/.exec(reported)?.[1];
  if (!version || (expected && version !== expected)) {
    throw new Error(`Olem 版本不符，程序报告 ${reported}`);
  }
  return version;
}

export function supportsBundledOlem(target) {
  return Boolean(hostTarget && (!target || target === hostTarget));
}

export function releaseAsset(version, sha256, platform, arch) {
  const target = targets[`${platform}-${arch}`];
  if (!target) throw new Error(`Olem 没有适用于 ${platform}-${arch} 的内置发布包`);
  if (!/^\d+\.\d+\.\d+(?:-[\w.-]+)?$/.test(version ?? "") || !/^[a-f0-9]{64}$/i.test(sha256 ?? "")) {
    throw new Error("请指定 CODEY_OLEM_VERSION 和对应平台的 CODEY_OLEM_SHA256。本地联调可用 CODEY_OLEM_SOURCE 指定源码目录。");
  }
  const name = `olem-v${version}-${target[0]}.${target[1]}`;
  return {
    name, version, sha256: sha256.toLowerCase(),
    url: `https://github.com/SuperGness/olem/releases/download/v${version}/${name}`,
  };
}

export function pinnedOlemAsset(platform = process.platform, arch = process.arch) {
  return releaseAsset(release.version, release.sha256[`${platform}-${arch}`], platform, arch);
}

function digest(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

export function unpackRelease(asset, bytes, stage, files) {
  if (digest(bytes) !== asset.sha256) throw new Error(`${asset.name} 的 SHA-256 校验失败`);
  const archive = join(stage, asset.name);
  writeFileSync(archive, bytes);
  // macOS 和 Windows 都自带 bsdtar，仅提取随应用分发的三个文件。
  execFileSync("tar", ["-xf", archive, "-C", stage, ...files], { stdio: "inherit" });
}

// 缓存原始压缩包，每次复用都重新校验。不能只凭版本号复用旧程序。
async function extractRelease(root, asset, stage, files) {
  const directory = join(root, "target", "olem-archives");
  const cached = join(directory, asset.sha256);
  if (lstatSync(cached, { throwIfNoEntry: false })?.isFile()) {
    const bytes = readFileSync(cached);
    if (digest(bytes) === asset.sha256) return unpackRelease(asset, bytes, stage, files);
  }
  const response = await fetch(asset.url, { signal: AbortSignal.timeout(120_000) });
  if (!response.ok) throw new Error(`下载 ${asset.name} 失败，HTTP ${response.status}`);
  unpackRelease(asset, Buffer.from(await response.arrayBuffer()), stage, files);
  mkdirSync(directory, { recursive: true });
  const tmp = mkdtempSync(join(directory, ".download-"));
  try {
    const file = join(tmp, asset.name);
    copyFileSync(join(stage, asset.name), file);
    renameSync(file, cached);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

function copyLocalBuild(source, root, profile, target, stage) {
  const output = join(root, "target", "olem-local");
  const args = ["build", "--locked", "-p", "olem-cli", "--bin", "olem", "--target-dir", output];
  if (target) args.push("--target", target);
  if (profile === "release") args.push("--release");
  execFileSync("cargo", args, { cwd: source, stdio: "inherit" });
  copyFileSync(join(output, target ?? "", profile === "release" ? "release" : "debug", binary), join(stage, binary));
  for (const name of ["LICENSE", "THIRD_PARTY_NOTICES.md"]) {
    copyFileSync(join(source, name), join(stage, name));
  }
}

// 开发者显式选择本地源码。发布任务只使用经校验的固定版本，不查找 PATH。
export async function prepareOlem({ root, output, profile, target, env = process.env }) {
  if (target && target !== hostTarget) {
    throw new Error("开发启动只能装载可在本机运行的 Olem");
  }
  const publishing = env.GITHUB_ACTIONS === "true" || env.CODEY_RELEASE_BUILD_ID;
  const override = env.CODEY_OLEM_VERSION || env.CODEY_OLEM_SHA256;
  if (publishing && (env.CODEY_OLEM_SOURCE || override)) {
    throw new Error("发布任务必须使用仓库指定的 Olem 版本和校验值");
  }
  const files = [binary, "LICENSE", "THIRD_PARTY_NOTICES.md"];
  mkdirSync(output, { recursive: true });
  const stage = mkdtempSync(join(output, ".olem-"));
  try {
    let expected;
    if (env.CODEY_OLEM_SOURCE) {
      copyLocalBuild(resolve(root, env.CODEY_OLEM_SOURCE), root, profile, target, stage);
    } else {
      const asset = override
        ? releaseAsset(env.CODEY_OLEM_VERSION, env.CODEY_OLEM_SHA256, process.platform, process.arch)
        : pinnedOlemAsset();
      await extractRelease(root, asset, stage, files);
      expected = asset.version;
    }

    for (const file of files) {
      const stat = lstatSync(join(stage, file));
      if (!stat.isFile() || !stat.size) throw new Error(`无效的 Olem 文件 ${file}`);
    }
    const executable = join(stage, binary);
    chmodSync(executable, 0o755);
    const version = readOlemVersion(executable, expected);
    const destination = join(output, binary);
    // Windows 上共享后台进程可能仍在使用同一份程序。
    if (!lstatSync(destination, { throwIfNoEntry: false })?.isFile()
        || digest(readFileSync(executable)) !== digest(readFileSync(destination))) {
      renameSync(executable, destination);
    }
    chmodSync(destination, 0o755);
    const licenses = join(output, "licenses", "Olem");
    mkdirSync(licenses, { recursive: true });
    for (const name of files.slice(1)) renameSync(join(stage, name), join(licenses, name));
    return version;
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}
