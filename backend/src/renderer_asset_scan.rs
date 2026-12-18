//! Codex 前端资源的离线扫描。
//!
//! rspack 构建把前端拆成上万个数字 chunk。若按通配地址拦截，每个加载的 chunk
//! 都要经 CDP 暂停一次，冷启动还要整份读回正文再预筛。这里直接读取安装包里的
//! 资源，找出含补丁复合前置规则的 chunk，补丁服务只拦截这些精确地址。结果按
//! 归档身份和补丁规则摘要缓存，同一 Codex 版本只扫一次。

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::renderer_asset_patch::{PatchAnchorMatcher, css_asset_name, numeric_asset_name};

/// ASAR 索引上限。Codex 26.1029 的索引约 3 MB，留足余量又不至于读入异常文件。
const MAX_ASAR_HEADER_BYTES: u64 = 64 << 20;
/// 单个脚本上限；超出说明归档异常，整次扫描作废并回到通配拦截。
const MAX_SCANNED_ASSET_BYTES: u64 = 64 << 20;
/// 条目数达到阈值才启用多线程扫描，避免小型夹具额外起线程。
const PARALLEL_SCAN_MIN_ENTRIES: usize = 16;
const MAX_SCAN_WORKERS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AssetScan {
    /// 含补丁前置规则的数字 chunk 与样式表，路径相对资源目录，如 `async/24191.589dcc9878.js`。
    pub(crate) candidates: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceIdentity {
    path: String,
    len: u64,
    modified_ms: u128,
}

#[derive(Serialize, Deserialize)]
struct CachedScan {
    source: SourceIdentity,
    #[serde(default)]
    anchors_sha256: Option<String>,
    scan: AssetScan,
}

pub(crate) struct ScanOutcome {
    pub(crate) scan: AssetScan,
    pub(crate) cached: bool,
    /// 缓存写失败只影响下次启动的速度，本次结果照常使用；由调用方记录。
    pub(crate) cache_write_error: Option<String>,
}

/// 读取缓存或按复合前置规则扫描安装包；规则集合摘要变化时自动失效重扫。
pub(crate) fn load_or_scan_with_matcher(
    app_dir: &Path,
    cache_file: &Path,
    matcher: &PatchAnchorMatcher,
) -> Result<ScanOutcome> {
    let source = AssetSource::locate(app_dir)?;
    let identity = source.identity()?;
    let anchors_sha256 = matcher.digest_hex();
    if let Some(scan) = read_cache(cache_file, &identity, anchors_sha256) {
        return Ok(ScanOutcome {
            scan,
            cached: true,
            cache_write_error: None,
        });
    }
    let scan = source.scan_with_matcher(matcher)?;
    let cached = CachedScan {
        source: identity,
        anchors_sha256: Some(anchors_sha256.to_string()),
        scan: scan.clone(),
    };
    let cache_write_error = serde_json::to_vec(&cached)
        .context("资源扫描缓存序列化失败")
        .and_then(|bytes| crate::fs_util::atomic_write(cache_file, &bytes))
        .err()
        .map(|error| format!("{error:#}"));
    Ok(ScanOutcome {
        scan,
        cached: false,
        cache_write_error,
    })
}

fn read_cache(
    cache_file: &Path,
    identity: &SourceIdentity,
    anchors_sha256: &str,
) -> Option<AssetScan> {
    let cached: CachedScan = serde_json::from_slice(&std::fs::read(cache_file).ok()?).ok()?;
    (cached.source == *identity && cached.anchors_sha256.as_deref() == Some(anchors_sha256))
        .then_some(cached.scan)
}

#[derive(Debug, PartialEq, Eq)]
enum AssetSource {
    /// `webview.asar` 或 `app.asar`；`unpacked` 指向同名 `.asar.unpacked` 目录。
    Asar { archive: PathBuf, unpacked: PathBuf },
    /// 未打包的 `resources/app` 目录。
    Directory { app: PathBuf },
}

impl AssetSource {
    fn locate(app_dir: &Path) -> Result<Self> {
        let resources = if app_dir
            .extension()
            .is_some_and(|extension| extension == "app")
        {
            vec![app_dir.join("Contents/Resources")]
        } else {
            vec![app_dir.join("resources"), app_dir.join("app/resources")]
        };
        for resources in resources {
            for archive_name in ["webview.asar", "app.asar"] {
                let archive = resources.join(archive_name);
                if archive.is_file() {
                    return Ok(Self::Asar {
                        unpacked: resources.join(format!("{archive_name}.unpacked")),
                        archive,
                    });
                }
            }
            let app = resources.join("app");
            if app.join("webview/assets").is_dir() {
                return Ok(Self::Directory { app });
            }
        }
        bail!("未找到 Codex 前端资源：{}", app_dir.display())
    }

    fn identity(&self) -> Result<SourceIdentity> {
        let path = match self {
            Self::Asar { archive, .. } => archive.clone(),
            Self::Directory { app } => app.join("webview/index.html"),
        };
        let metadata = std::fs::metadata(&path)
            .with_context(|| format!("无法读取 Codex 资源信息：{}", path.display()))?;
        let modified_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_millis());
        Ok(SourceIdentity {
            path: path.to_string_lossy().into_owned(),
            len: metadata.len(),
            modified_ms,
        })
    }

    fn scan_with_matcher(&self, matcher: &PatchAnchorMatcher) -> Result<AssetScan> {
        match self {
            Self::Asar { archive, unpacked } => scan_asar(archive, unpacked, matcher),
            Self::Directory { app } => scan_directory(&app.join("webview/assets"), matcher),
        }
    }
}

fn scannable_asset_name(name: &str) -> bool {
    numeric_asset_name(name) || css_asset_name(name)
}

fn is_css_path(path: &str) -> bool {
    path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(".css")
}

/// 资源目录里的数字 chunk 与带哈希样式表：根目录与 `async/` 子目录，规则与拦截时一致。
fn scannable_asset_paths<'a>(
    entries: impl Iterator<Item = (&'a str, bool)>,
    prefix: &str,
    found: &mut Vec<String>,
) {
    for (name, is_file) in entries {
        if is_file && scannable_asset_name(name) {
            found.push(format!("{prefix}{name}"));
        }
    }
}

enum AsarEntryLocation {
    Packed { start: u64 },
    Unpacked { path: PathBuf },
}

struct AsarScanEntry {
    relative: String,
    is_css: bool,
    size: usize,
    location: AsarEntryLocation,
}

impl AsarScanEntry {
    fn read_into(&self, archive: &File, buffer: &mut Vec<u8>) -> Result<()> {
        buffer.resize(self.size, 0);
        match &self.location {
            AsarEntryLocation::Packed { start } => read_exact_at(archive, buffer, *start)
                .with_context(|| format!("无法读取 ASAR 条目：{}", self.relative)),
            AsarEntryLocation::Unpacked { path } => File::open(path)
                .and_then(|mut unpacked| unpacked.read_exact(buffer))
                .with_context(|| format!("无法读取未打包资源：{}", path.display())),
        }
    }
}

#[cfg(unix)]
fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.read_exact_at(buf, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let read = file.seek_read(buf, offset)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "failed to fill whole buffer",
            ));
        }
        offset += read as u64;
        buf = &mut buf[read..];
    }
    Ok(())
}

fn worker_count_for(total: usize) -> usize {
    if total < PARALLEL_SCAN_MIN_ENTRIES {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .clamp(1, MAX_SCAN_WORKERS)
        .min(total)
}

fn scan_asar_slice(
    archive: &Path,
    #[cfg(unix)] shared_file: &File,
    entries: &[AsarScanEntry],
    matcher: &PatchAnchorMatcher,
) -> Result<Vec<String>> {
    #[cfg(windows)]
    let local_file = File::open(archive)
        .with_context(|| format!("无法打开 Codex 归档：{}", archive.display()))?;
    #[cfg(unix)]
    let _ = archive;
    #[cfg(unix)]
    let reader = shared_file;
    #[cfg(windows)]
    let reader = &local_file;

    let mut matched = Vec::new();
    let mut buffer = Vec::new();
    for entry in entries {
        entry.read_into(reader, &mut buffer)?;
        if matcher.matches_asset_bytes(entry.is_css, &buffer) {
            matched.push(entry.relative.clone());
        }
    }
    Ok(matched)
}

fn read_asar_index(archive: &Path, unpacked: &Path) -> Result<(File, Vec<AsarScanEntry>)> {
    let mut file = File::open(archive)
        .with_context(|| format!("无法打开 Codex 归档：{}", archive.display()))?;
    let archive_len = file.metadata().context("无法读取 Codex 归档大小")?.len();
    let mut prefix = [0u8; 16];
    file.read_exact(&mut prefix)
        .context("无法读取 ASAR 长度信息")?;
    let header_size = u64::from(u32::from_le_bytes(prefix[4..8].try_into()?));
    let json_size = u64::from(u32::from_le_bytes(prefix[12..16].try_into()?));
    ensure!(
        u32::from_le_bytes(prefix[0..4].try_into()?) == 4
            && header_size <= MAX_ASAR_HEADER_BYTES
            && json_size > 0
            && json_size + 8 <= header_size,
        "ASAR 索引长度无效"
    );
    let data_start = 8 + header_size;
    ensure!(data_start <= archive_len, "ASAR 索引超出归档长度");
    let mut header = vec![0u8; usize::try_from(json_size)?];
    file.read_exact(&mut header).context("无法读取 ASAR 索引")?;
    let header: Value = serde_json::from_slice(&header).context("无法解析 ASAR 索引")?;
    let assets = ["webview", "assets"]
        .iter()
        .try_fold(&header, |node, name| node.get("files")?.get(*name))
        .and_then(|node| node.get("files"))
        .and_then(Value::as_object)
        .context("ASAR 中没有 webview/assets 目录")?;

    let mut raw_entries: Vec<(String, &Value)> = Vec::new();
    for (name, node) in assets {
        if name == "async" {
            if let Some(children) = node.get("files").and_then(Value::as_object) {
                for (child, child_node) in children {
                    if child_node.get("files").is_none() && scannable_asset_name(child) {
                        raw_entries.push((format!("async/{child}"), child_node));
                    }
                }
            }
        } else if node.get("files").is_none() && scannable_asset_name(name) {
            raw_entries.push((name.clone(), node));
        }
    }

    let mut entries = Vec::with_capacity(raw_entries.len());
    for (relative, node) in raw_entries {
        let size = node
            .get("size")
            .and_then(Value::as_u64)
            .with_context(|| format!("ASAR 条目缺少大小：{relative}"))?;
        ensure!(size <= MAX_SCANNED_ASSET_BYTES, "ASAR 条目过大：{relative}");
        let location = if node.get("unpacked").and_then(Value::as_bool) == Some(true) {
            AsarEntryLocation::Unpacked {
                path: unpacked.join("webview/assets").join(&relative),
            }
        } else {
            let offset = node
                .get("offset")
                .and_then(Value::as_str)
                .and_then(|offset| offset.parse::<u64>().ok())
                .with_context(|| format!("ASAR 条目缺少偏移：{relative}"))?;
            let start = data_start
                .checked_add(offset)
                .filter(|start| {
                    start
                        .checked_add(size)
                        .is_some_and(|end| end <= archive_len)
                })
                .with_context(|| format!("ASAR 条目超出归档长度：{relative}"))?;
            AsarEntryLocation::Packed { start }
        };
        let is_css = is_css_path(&relative);
        entries.push(AsarScanEntry {
            relative,
            is_css,
            size: usize::try_from(size)?,
            location,
        });
    }

    // 按归档偏移升序排列，保证各工作线程顺序读取归档页缓存。
    entries.sort_by_key(|entry| match entry.location {
        AsarEntryLocation::Packed { start } => (0u8, start),
        AsarEntryLocation::Unpacked { .. } => (1u8, 0),
    });
    Ok((file, entries))
}

fn scan_asar(archive: &Path, unpacked: &Path, matcher: &PatchAnchorMatcher) -> Result<AssetScan> {
    let (file, entries) = read_asar_index(archive, unpacked)?;
    #[cfg(windows)]
    drop(file);
    let workers = worker_count_for(entries.len());
    let mut candidates = if workers <= 1 {
        #[cfg(unix)]
        {
            scan_asar_slice(archive, &file, &entries, matcher)?
        }
        #[cfg(windows)]
        {
            scan_asar_slice(archive, &entries, matcher)?
        }
    } else {
        let chunk_size = entries.len().div_ceil(workers);
        std::thread::scope(|scope| -> Result<Vec<String>> {
            let mut handles = Vec::with_capacity(workers);
            for chunk in entries.chunks(chunk_size) {
                #[cfg(unix)]
                let shared_file = &file;
                handles.push(scope.spawn(move || {
                    #[cfg(unix)]
                    {
                        scan_asar_slice(archive, shared_file, chunk, matcher)
                    }
                    #[cfg(windows)]
                    {
                        scan_asar_slice(archive, chunk, matcher)
                    }
                }));
            }
            let mut combined = Vec::new();
            for handle in handles {
                let part = handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("ASAR 扫描线程异常退出"))??;
                combined.extend(part);
            }
            Ok(combined)
        })?
    };

    candidates.sort();
    Ok(AssetScan { candidates })
}

fn scan_directory_slice(
    assets: &Path,
    paths: &[String],
    matcher: &PatchAnchorMatcher,
) -> Result<Vec<String>> {
    use std::io::Read as _;
    let mut matched = Vec::new();
    // 复用单块缓冲消除数千个资产文件的重复堆分配。
    let mut buffer = Vec::with_capacity(256 * 1024);
    for relative in paths {
        let path = assets.join(relative);
        let size = std::fs::metadata(&path)?.len();
        ensure!(size <= MAX_SCANNED_ASSET_BYTES, "资源文件过大：{relative}");
        buffer.clear();
        let mut file = std::fs::File::open(&path)
            .with_context(|| format!("无法读取资源文件：{}", path.display()))?;
        file.read_to_end(&mut buffer)
            .with_context(|| format!("无法读取资源文件：{}", path.display()))?;
        if matcher.matches_asset_bytes(is_css_path(relative), &buffer) {
            matched.push(relative.clone());
        }
    }
    Ok(matched)
}

fn scan_directory(assets: &Path, matcher: &PatchAnchorMatcher) -> Result<AssetScan> {
    let list = |dir: &Path| -> Result<Vec<(String, bool)>> {
        let mut names = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(names),
            Err(error) => {
                return Err(error).with_context(|| format!("无法列出资源目录：{}", dir.display()));
            }
        };
        for entry in entries {
            let entry = entry?;
            names.push((
                entry.file_name().to_string_lossy().into_owned(),
                entry.file_type()?.is_file(),
            ));
        }
        Ok(names)
    };
    let mut paths = Vec::new();
    let root = list(assets)?;
    scannable_asset_paths(
        root.iter().map(|(name, file)| (name.as_str(), *file)),
        "",
        &mut paths,
    );
    let nested = list(&assets.join("async"))?;
    scannable_asset_paths(
        nested.iter().map(|(name, file)| (name.as_str(), *file)),
        "async/",
        &mut paths,
    );
    let workers = worker_count_for(paths.len());
    let mut candidates = if workers <= 1 {
        scan_directory_slice(assets, &paths, matcher)?
    } else {
        let chunk_size = paths.len().div_ceil(workers);
        std::thread::scope(|scope| -> Result<Vec<String>> {
            let mut handles = Vec::with_capacity(workers);
            for chunk in paths.chunks(chunk_size) {
                handles.push(scope.spawn(move || scan_directory_slice(assets, chunk, matcher)));
            }
            let mut combined = Vec::new();
            for handle in handles {
                let part = handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("资源目录扫描线程异常退出"))??;
                combined.extend(part);
            }
            Ok(combined)
        })?
    };
    candidates.sort();
    Ok(AssetScan { candidates })
}

#[cfg(test)]
mod tests {
    use super::*;

    // CODEY_TEST_CODEX_APP=/Applications/ChatGPT.app cargo test -p codey --lib installed_renderer_assets -- --ignored --nocapture
    #[test]
    #[ignore = "需要已安装的 Codex 和 Node.js，仅读取应用资源"]
    fn installed_renderer_assets() -> Result<()> {
        use std::io::{BufWriter, Write};
        use std::process::{Command, Stdio};

        let app =
            std::env::var_os("CODEY_TEST_CODEX_APP").context("请设置 CODEY_TEST_CODEX_APP")?;
        let AssetSource::Asar { archive, unpacked } = AssetSource::locate(Path::new(&app))? else {
            bail!("请选择包含 ASAR 归档的 Codex 安装目录");
        };
        let script = crate::renderer_asset_patch::renderer_asset_patch_document_script();
        let matcher = PatchAnchorMatcher::for_script(script)?;
        let (file, entries) = read_asar_index(&archive, &unpacked)?;
        let mut checker = Command::new("node")
            .arg("--experimental-vm-modules")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../tests/helpers/installed-renderer.mjs"
            ))
            .stdin(Stdio::piped())
            .spawn()
            .context("无法启动 Node.js 渲染补丁检查")?;
        let mut input = BufWriter::new(checker.stdin.take().unwrap());
        let mut buffer = Vec::new();
        for entry in &entries {
            entry.read_into(&file, &mut buffer)?;
            if matcher.matches_asset_bytes(entry.is_css, &buffer) {
                let source =
                    std::str::from_utf8(&buffer).with_context(|| entry.relative.clone())?;
                serde_json::to_writer(&mut input, &(&entry.relative, source))?;
                writeln!(input)?;
            }
        }
        input.flush()?;
        drop(input);
        ensure!(
            checker.wait()?.success(),
            "安装包中的渲染资源未通过补丁检查"
        );
        Ok(())
    }

    fn test_matcher() -> PatchAnchorMatcher {
        PatchAnchorMatcher::for_script(
            r#"/*codey-renderer-patch-rules*/[
                {"allOf":["sendMessageFromView"]},
                {"allOf":["serviceTierAccess:"]},
                {"kind":"css","allOf":[":has([data-state=open])"]}
            ]/*end-codey-renderer-patch-rules*/"#,
        )
        .unwrap()
    }

    /// 按 Electron ASAR 格式写一个最小归档：Pickle 头 + JSON 索引 + 正文。
    fn write_asar(path: &Path, files: &[(&str, &[u8])], unpacked: &[&str]) {
        let mut body = Vec::new();
        let mut tree = serde_json::json!({ "files": {} });
        for (relative, contents) in files {
            let mut node = &mut tree;
            let parts: Vec<&str> = relative.split('/').collect();
            for part in &parts[..parts.len() - 1] {
                node = node["files"]
                    .as_object_mut()
                    .unwrap()
                    .entry(part.to_string())
                    .or_insert_with(|| serde_json::json!({ "files": {} }));
            }
            let entry = if unpacked.contains(relative) {
                serde_json::json!({ "size": contents.len(), "unpacked": true })
            } else {
                let entry =
                    serde_json::json!({ "size": contents.len(), "offset": body.len().to_string() });
                body.extend_from_slice(contents);
                entry
            };
            node["files"][parts[parts.len() - 1]] = entry;
        }
        let json = serde_json::to_vec(&tree).unwrap();
        let padded = json.len().div_ceil(4) * 4;
        let header_size = (padded + 8) as u32;
        let mut archive = Vec::new();
        archive.extend_from_slice(&4u32.to_le_bytes());
        archive.extend_from_slice(&header_size.to_le_bytes());
        archive.extend_from_slice(&(header_size - 4).to_le_bytes());
        archive.extend_from_slice(&(json.len() as u32).to_le_bytes());
        archive.extend_from_slice(&json);
        archive.resize(8 + header_size as usize, 0);
        archive.extend_from_slice(&body);
        std::fs::write(path, archive).unwrap();
    }

    #[test]
    fn asar_scan_keeps_only_matching_js_and_css_assets_with_separated_rules() {
        let temp = tempfile::tempdir().unwrap();
        let resources = temp.path().join("Codex.app/Contents/Resources");
        std::fs::create_dir_all(resources.join("app.asar.unpacked/webview/assets/async")).unwrap();
        std::fs::write(
            resources.join("app.asar.unpacked/webview/assets/async/5.dddddddddd.js"),
            b"x.sendMessageFromView(y)",
        )
        .unwrap();
        write_asar(
            &resources.join("app.asar"),
            &[
                ("package.json", b"{}"),
                ("webview/index.html", b"<html>"),
                ("webview/assets/1.aaaaaaaaaa.js", b"export const icon=1"),
                ("webview/assets/2.bbbbbbbbbb.js", b"{serviceTierAccess:a}"),
                (
                    "webview/assets/async/3.cccccccccc.js",
                    b"r?.sendMessageFromView&&r()",
                ),
                // JS chunk containing a CSS rule literal must NOT match CSS-only rules.
                (
                    "webview/assets/async/4.eeeeeeeeee.js",
                    b"const s=':has([data-state=open])';",
                ),
                (
                    "webview/assets/async/5.dddddddddd.js",
                    b"x.sendMessageFromView(y)",
                ),
                (
                    "webview/assets/named-90eb42395b7d.js",
                    b"sendMessageFromView",
                ),
                (
                    "webview/assets/async/e77f816560c6.css",
                    b".group:has([data-state=open]){opacity:1}",
                ),
                // CSS asset containing a JS rule literal must NOT match JS-only rules.
                (
                    "webview/assets/async/9012f383f623.css",
                    b"/* sendMessageFromView */ .plain{color:red}",
                ),
                (
                    "webview/assets/hoots-spritesheet-v8.52075ad356.webp",
                    b"RIFF",
                ),
            ],
            &["webview/assets/async/5.dddddddddd.js"],
        );
        let cache = temp.path().join("scan.json");
        let matcher = test_matcher();
        let first =
            load_or_scan_with_matcher(&temp.path().join("Codex.app"), &cache, &matcher).unwrap();
        assert!(!first.cached);
        assert_eq!(
            first.scan.candidates,
            [
                "2.bbbbbbbbbb.js",
                "async/3.cccccccccc.js",
                "async/5.dddddddddd.js",
                "async/e77f816560c6.css",
            ]
        );
        let second =
            load_or_scan_with_matcher(&temp.path().join("Codex.app"), &cache, &matcher).unwrap();
        assert!(second.cached);
        assert_eq!(second.scan, first.scan);
    }

    #[test]
    fn scan_handles_large_entries_and_parallel_batches() {
        let temp = tempfile::tempdir().unwrap();
        let resources = temp.path().join("Codex.app/Contents/Resources");
        std::fs::create_dir_all(&resources).unwrap();
        let mut large = vec![b'x'; 65_530];
        large.extend_from_slice(b"sendMessageFromView");
        let mut owned: Vec<(String, Vec<u8>)> = (0..32)
            .map(|i| {
                (
                    format!("webview/assets/async/{}.{:08x}.js", 100 + i, i + 1),
                    if i % 10 == 0 {
                        b"serviceTierAccess:".to_vec()
                    } else {
                        b"plain".to_vec()
                    },
                )
            })
            .collect();
        owned.push(("webview/assets/async/1.aaaaaaaaaa.js".into(), large));
        owned.push((
            "webview/assets/2.bbbbbbbbbb.js".into(),
            b"serviceTierAccess:".to_vec(),
        ));
        let files: Vec<(&str, &[u8])> = owned
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_slice()))
            .collect();
        write_asar(&resources.join("app.asar"), &files, &[]);
        let scan = load_or_scan_with_matcher(
            &temp.path().join("Codex.app"),
            &temp.path().join("scan.json"),
            &test_matcher(),
        )
        .unwrap()
        .scan;
        assert_eq!(
            scan.candidates,
            [
                "2.bbbbbbbbbb.js",
                "async/1.aaaaaaaaaa.js",
                "async/100.00000001.js",
                "async/110.0000000b.js",
                "async/120.00000015.js",
                "async/130.0000001f.js",
            ]
        );
    }

    #[test]
    fn unpacked_app_directories_are_scanned_and_a_changed_archive_rescans() {
        let temp = tempfile::tempdir().unwrap();
        let assets = temp.path().join("Codex/resources/app/webview/assets");
        std::fs::create_dir_all(assets.join("async")).unwrap();
        std::fs::write(assets.parent().unwrap().join("index.html"), b"<html>").unwrap();
        std::fs::write(assets.join("async/7.0123456789.js"), b"serviceTierAccess:").unwrap();
        std::fs::write(assets.join("8.0123456789.js"), b"none").unwrap();
        let cache = temp.path().join("scan.json");
        let app_dir = temp.path().join("Codex");
        let matcher = test_matcher();
        let scan = load_or_scan_with_matcher(&app_dir, &cache, &matcher)
            .unwrap()
            .scan;
        assert_eq!(scan.candidates, ["async/7.0123456789.js"]);

        std::fs::write(
            assets.parent().unwrap().join("index.html"),
            b"<html>updated",
        )
        .unwrap();
        assert!(
            !load_or_scan_with_matcher(&app_dir, &cache, &matcher)
                .unwrap()
                .cached
        );
    }

    #[test]
    fn missing_or_corrupt_archives_fail_instead_of_guessing() {
        let temp = tempfile::tempdir().unwrap();
        let matcher = test_matcher();
        assert!(
            load_or_scan_with_matcher(temp.path(), &temp.path().join("scan.json"), &matcher)
                .is_err()
        );
        let resources = temp.path().join("Codex.app/Contents/Resources");
        std::fs::create_dir_all(&resources).unwrap();
        std::fs::write(resources.join("app.asar"), b"not an archive").unwrap();
        assert!(
            load_or_scan_with_matcher(
                &temp.path().join("Codex.app"),
                &temp.path().join("scan.json"),
                &matcher,
            )
            .is_err()
        );
    }

    #[test]
    fn compound_matcher_requires_all_literals_and_invalidates_changed_rules() {
        let temp = tempfile::tempdir().unwrap();
        let resources = temp.path().join("Codex.app/Contents/Resources");
        std::fs::create_dir_all(&resources).unwrap();
        write_asar(
            &resources.join("app.asar"),
            &[
                (
                    "webview/assets/async/1.11111111.js",
                    b"totalASTLRUCacheSize:100 poolSize:4",
                ),
                (
                    "webview/assets/async/2.22222222.js",
                    b"workerFactory:k poolSize:4 totalASTLRUCacheSize:100",
                ),
            ],
            &[],
        );
        let cache = temp.path().join("scan.json");
        let app_dir = temp.path().join("Codex.app");
        let matcher_a = PatchAnchorMatcher::for_script(
            r#"/*codey-renderer-patch-rules*/[{"allOf":["totalASTLRUCacheSize:","poolSize:","workerFactory:"]}]/*end-codey-renderer-patch-rules*/"#,
        )
        .unwrap();
        let first = load_or_scan_with_matcher(&app_dir, &cache, &matcher_a).unwrap();
        assert!(!first.cached);
        assert_eq!(first.scan.candidates, ["async/2.22222222.js"]);
        let second = load_or_scan_with_matcher(&app_dir, &cache, &matcher_a).unwrap();
        assert!(second.cached);

        let matcher_b = PatchAnchorMatcher::for_script(
            r#"/*codey-renderer-patch-rules*/[{"allOf":["totalASTLRUCacheSize:"]}]/*end-codey-renderer-patch-rules*/"#,
        )
        .unwrap();
        let third = load_or_scan_with_matcher(&app_dir, &cache, &matcher_b).unwrap();
        assert!(!third.cached);
        assert_eq!(
            third.scan.candidates,
            ["async/1.11111111.js", "async/2.22222222.js"]
        );
    }

    #[test]
    fn split_webview_asar_is_preferred_over_main_only_app_asar() {
        let temp = tempfile::tempdir().unwrap();
        let app_dir = temp.path().join("ChatGPT.app");
        let resources = app_dir.join("Contents/Resources");
        std::fs::create_dir_all(resources.join("webview.asar.unpacked/webview/assets/async"))
            .unwrap();
        std::fs::write(
            resources.join("webview.asar.unpacked/webview/assets/async/9.ffffffffff.js"),
            b"x.sendMessageFromView(y)",
        )
        .unwrap();

        let cache = temp.path().join("scan.json");
        let matcher = test_matcher();

        // 先写入单归档 app.asar 缓存，验证升级为拆分归档后缓存会自动失效重扫。
        write_asar(
            &resources.join("app.asar"),
            &[
                ("package.json", b"{}"),
                ("webview/index.html", b"<html>"),
                ("webview/assets/1.aaaaaaaaaa.js", b"{serviceTierAccess:a}"),
            ],
            &[],
        );
        let legacy = load_or_scan_with_matcher(&app_dir, &cache, &matcher).unwrap();
        assert!(!legacy.cached);
        assert_eq!(legacy.scan.candidates, ["1.aaaaaaaaaa.js"]);

        // 拆分归档布局：app.asar 仅有主进程文件（无 webview/assets），webview.asar 承载前端资源。
        write_asar(
            &resources.join("app.asar"),
            &[
                ("package.json", b"{}"),
                (".vite/build/main.js", b"console.log('main')"),
            ],
            &[],
        );
        let webview_asar = resources.join("webview.asar");
        write_asar(
            &webview_asar,
            &[
                ("webview/index.html", b"<html>"),
                ("webview/assets/2.bbbbbbbbbb.js", b"{serviceTierAccess:b}"),
                ("webview/assets/3.cccccccccc.js", b"export const noop = 1;"),
                (
                    "webview/assets/async/9.ffffffffff.js",
                    b"x.sendMessageFromView(y)",
                ),
                (
                    "webview/assets/async/e77f816560c6.css",
                    b".group:has([data-state=open]){opacity:1}",
                ),
            ],
            &["webview/assets/async/9.ffffffffff.js"],
        );

        let source = AssetSource::locate(&app_dir).unwrap();
        assert_eq!(
            source,
            AssetSource::Asar {
                archive: webview_asar.clone(),
                unpacked: resources.join("webview.asar.unpacked"),
            }
        );

        let identity = source.identity().unwrap();
        assert_eq!(identity.path, webview_asar.to_string_lossy());
        assert_eq!(
            identity.len,
            std::fs::metadata(&webview_asar).unwrap().len()
        );
        assert_ne!(
            identity.len,
            std::fs::metadata(resources.join("app.asar")).unwrap().len()
        );

        let direct_scan = source.scan_with_matcher(&matcher).unwrap();
        assert_eq!(
            direct_scan.candidates,
            [
                "2.bbbbbbbbbb.js",
                "async/9.ffffffffff.js",
                "async/e77f816560c6.css",
            ]
        );

        let split_outcome = load_or_scan_with_matcher(&app_dir, &cache, &matcher).unwrap();
        assert!(!split_outcome.cached);
        assert_eq!(split_outcome.scan, direct_scan);
        assert!(
            load_or_scan_with_matcher(&app_dir, &cache, &matcher)
                .unwrap()
                .cached
        );

        // 非 .app 目录布局（如 Windows resources/）同样优先选择 webview.asar，缺失时回退 app.asar。
        let win_app = temp.path().join("Codex");
        let win_resources = win_app.join("resources");
        std::fs::create_dir_all(&win_resources).unwrap();
        std::fs::write(win_resources.join("app.asar"), b"placeholder").unwrap();
        std::fs::write(win_resources.join("webview.asar"), b"placeholder").unwrap();
        assert_eq!(
            AssetSource::locate(&win_app).unwrap(),
            AssetSource::Asar {
                archive: win_resources.join("webview.asar"),
                unpacked: win_resources.join("webview.asar.unpacked"),
            }
        );
        std::fs::remove_file(win_resources.join("webview.asar")).unwrap();
        assert_eq!(
            AssetSource::locate(&win_app).unwrap(),
            AssetSource::Asar {
                archive: win_resources.join("app.asar"),
                unpacked: win_resources.join("app.asar.unpacked"),
            }
        );
    }
}
