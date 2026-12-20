import { lstatSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";

const pngMagic = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);

export function extractIcoPngFrame(icoBuffer, preferredSize = 32) {
  if (!Buffer.isBuffer(icoBuffer) || icoBuffer.length < 6) return null;
  if (icoBuffer.readUInt16LE(0) !== 0 || icoBuffer.readUInt16LE(2) !== 1) return null;
  const count = icoBuffer.readUInt16LE(4);
  for (let index = 0; index < count; index += 1) {
    const entryOffset = 6 + index * 16;
    if (entryOffset + 16 > icoBuffer.length) break;
    const width = icoBuffer[entryOffset] || 256;
    const height = icoBuffer[entryOffset + 1] || 256;
    const bytesInRes = icoBuffer.readUInt32LE(entryOffset + 8);
    const imageOffset = icoBuffer.readUInt32LE(entryOffset + 12);
    if (width !== preferredSize || height !== preferredSize) continue;
    if (bytesInRes <= pngMagic.length || imageOffset + bytesInRes > icoBuffer.length) continue;
    const slice = icoBuffer.subarray(imageOffset, imageOffset + bytesInRes);
    if (slice.subarray(0, pngMagic.length).equals(pngMagic)) return slice;
  }
  return null;
}

export function loadInjectAppIconDataUrl(root) {
  try {
    const frame = extractIcoPngFrame(readFileSync(join(root, "backend/icons/Codey.ico")), 32);
    if (frame) return `data:image/png;base64,${frame.toString("base64")}`;
  } catch {}
  return `data:image/png;base64,${readFileSync(join(root, "backend/icons/favicon.png")).toString("base64")}`;
}

// 只替换内容变化的文件，保留其余文件的修改时间，避免 Cargo 重编译。
export function writeBuildOutputs(directory, outputs) {
  const root = resolve(directory);
  const files = new Map();
  const directories = new Set([root]);
  for (const [name, source] of outputs) {
    const path = resolve(root, name);
    const rel = relative(root, path);
    if (!rel || isAbsolute(rel) || rel === ".." || rel.startsWith(".." + sep)) {
      throw new Error("构建产物路径超出输出目录 " + name);
    }
    files.set(path, Buffer.from(source));
    for (let dir = dirname(path); !directories.has(dir); dir = dirname(dir)) directories.add(dir);
  }

  mkdirSync(root, { recursive: true });
  if (lstatSync(root).isSymbolicLink()) throw new Error("构建输出目录不能是符号链接 " + root);
  const conflicts = [];
  const obsolete = [];
  function inspect(path) {
    for (const entry of readdirSync(path, { withFileTypes: true })) {
      const child = join(path, entry.name);
      if (entry.isDirectory() && directories.has(child)) {
        inspect(child);
      } else if (entry.isFile() && files.has(child)) {
        if (readFileSync(child).equals(files.get(child))) files.delete(child);
      } else if (directories.has(child) || files.has(child)) {
        conflicts.push(child);
      } else {
        obsolete.push(child);
      }
    }
  }
  inspect(root);

  // 全部写入成功后再逐文件原子替换。新资源就位前保留上一版依赖的旧文件。
  const staging = mkdtempSync(join(dirname(root), ".codey-build-"));
  try {
    for (const [path, bytes] of files) {
      const temp = join(staging, relative(root, path));
      mkdirSync(dirname(temp), { recursive: true });
      writeFileSync(temp, bytes);
    }
    for (const path of conflicts) rmSync(path, { recursive: true });
    for (const path of files.keys()) {
      mkdirSync(dirname(path), { recursive: true });
      renameSync(join(staging, relative(root, path)), path);
    }
    for (const path of obsolete) rmSync(path, { recursive: true });
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}
