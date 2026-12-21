import { chmodSync, copyFileSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join, resolve } from "node:path";
import { spawnSync } from "node:child_process";
import { prepareOlem } from "./olem.mjs";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const { version } = JSON.parse(readFileSync(join(root, "package.json"), "utf8"));

if (process.env.CODEY_SKIP_OVERLAY_BUILD === "1") {
  for (const file of ["codey-overlay.js", "codey-request-logs.js"]) {
    if (!existsSync(join(root, "dist-overlay", file))) {
      throw new Error(
        `CODEY_SKIP_OVERLAY_BUILD=1 但 dist-overlay/${file} 不存在，请先运行 pnpm run vite:build`,
      );
    }
  }
} else {
  const overlay = spawnSync(
    process.execPath,
    [join(root, "scripts", "build-overlay.mjs")],
    { cwd: root, stdio: "inherit" },
  );

  if (overlay.error) throw overlay.error;
  if (overlay.status !== 0) process.exit(overlay.status ?? 1);
}

const output = join(root, "target", "release");
const olemVersion = await prepareOlem({ root, output, profile: "release" });
const cargo = spawnSync(
  "cargo",
  [
    "build",
    "--release",
    "--target-dir", join(root, "target"),
    "-p",
    "codey",
    "--locked",
    "--bin", "codey",
    "--manifest-path",
    join(root, "Cargo.toml"),
  ],
  {
    cwd: root,
    stdio: "inherit",
    // 上面已经生成 dist-overlay，告知 backend/build.rs 不必再跑一次 Vite。
    env: { ...process.env, CODEY_SKIP_OVERLAY_BUILD: "1", CODEY_OLEM_VERSION: olemVersion },
  },
);

if (cargo.status !== 0) process.exit(cargo.status ?? 1);
if (process.platform !== "darwin") process.exit(0);

const binary = join(output, "codey");
const olemBinary = join(output, "olem");
const app = join(output, "bundle", "macos", "Codey.app");
const contents = join(app, "Contents");
const macos = join(contents, "MacOS");
const resources = join(contents, "Resources");
const bundledBinary = join(macos, "codey");
const bundledOlemBinary = join(macos, "olem");

rmSync(app, { recursive: true, force: true });
mkdirSync(macos, { recursive: true });
mkdirSync(resources, { recursive: true });
copyFileSync(binary, bundledBinary);
copyFileSync(olemBinary, bundledOlemBinary);
copyFileSync(join(root, "backend", "icons", "Codey.icns"), join(resources, "Codey.icns"));
for (const [source, destination] of [
  ["README.md", "README.md"],
  ["LICENSE", "LICENSE"],
  ["THIRD_PARTY_NOTICES.md", "THIRD_PARTY_NOTICES.md"],
  ["target/release/licenses/Olem/LICENSE", "licenses/Olem/LICENSE"],
  ["target/release/licenses/Olem/THIRD_PARTY_NOTICES.md", "licenses/Olem/THIRD_PARTY_NOTICES.md"],
]) {
  const bundledDestination = join(resources, ...destination.split("/"));
  mkdirSync(dirname(bundledDestination), { recursive: true });
  copyFileSync(join(root, ...source.split("/")), bundledDestination);
}
chmodSync(bundledBinary, 0o755);
chmodSync(bundledOlemBinary, 0o755);
writeFileSync(
  join(contents, "Info.plist"),
  `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
  <key>CFBundleDisplayName</key><string>Codey</string>
  <key>CFBundleExecutable</key><string>codey</string>
  <key>CFBundleIdentifier</key><string>com.codey.codex-fixer</string>
  <key>CFBundleIconFile</key><string>Codey</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Codey</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>${version}</string>
  <key>CFBundleVersion</key><string>${version}</string>
  <key>CodeyOlemVersion</key><string>${olemVersion}</string>
  <key>LSMinimumSystemVersion</key><string>10.13</string>
  <key>LSMultipleInstancesProhibited</key><true/>
  <key>LSUIElement</key><true/>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
`,
);

if (process.env.CODEY_SKIP_CODESIGN !== "1") {
  const codesign = spawnSync(
    "codesign",
    ["--force", "--deep", "--sign", "-", app],
    { cwd: root, stdio: "inherit" },
  );
  if (codesign.status !== 0) process.exit(codesign.status ?? 1);
}

console.log(`Codey macOS app: ${app}`);
