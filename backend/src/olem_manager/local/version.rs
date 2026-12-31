//! 版本提示只用于展示。启用时仍对实际程序做 MCP 握手和工具检查。
use super::{install, native_path, policy};
use crate::semver::Version;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::io::AsyncReadExt;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VersionInfo {
    pub(super) version: String,
    pub(super) compatible: bool,
    source: Source,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum Source {
    Package,
    Binary,
    Checked,
    Verified,
}

impl VersionInfo {
    fn new(version: &str, source: Source) -> Option<Self> {
        if version.len() > 64 || Version::parse(version).is_err() {
            return None;
        }
        Some(Self {
            version: version.to_string(),
            compatible: policy().version(version).is_some(),
            source,
        })
    }

    pub(super) fn verified(version: &str) -> Option<Self> {
        Self::new(version, Source::Verified)
    }
}

// 只认平台包或官方 CLI 的 vendor 目录，不从任意项目的 package.json 推断版本。
fn package_version(binary: &Path) -> Option<VersionInfo> {
    let dir = binary.parent()?;
    let package = dir.parent()?;
    if !package.parent()?.ends_with("@olemer") || binary.file_name()? != install::BINARY {
        return None;
    }
    let name = package.file_name()?.to_str()?;
    if !(name == "cli" && dir.ends_with("vendor")
        || name.starts_with("cli-") && dir.ends_with("bin"))
    {
        return None;
    }
    let data = crate::fs_util::read_bounded(&package.join("package.json"), 128 * 1024).ok()?;
    let doc: serde_json::Value = serde_json::from_slice(&data).ok()?;
    if doc["name"] != format!("@olemer/{name}") {
        return None;
    }
    VersionInfo::new(doc["version"].as_str()?, Source::Package)
}

// 官方单文件发行包没有版本清单。仅匹配自带安装提示中的 Olem 版本，避免读到依赖版本。
fn binary_version(reader: impl Read) -> Option<VersionInfo> {
    const OVERLAP: usize = 128;
    let markers = [
        (
            memchr::memmem::Finder::new(b"stage permanent self-contained olem binary (v"),
            b")".as_slice(),
        ),
        (
            memchr::memmem::Finder::new(b"Staged Olem v"),
            b" binary at ".as_slice(),
        ),
    ];
    let mut reader = reader.take(install::MAX_PROGRAM);
    let mut buffer = vec![0; 128 * 1024];
    let mut saved = 0;
    loop {
        let n = reader.read(&mut buffer[saved..]).ok()?;
        if n == 0 {
            return None;
        }
        let end = saved + n;
        for (marker, suffix) in &markers {
            for i in marker.find_iter(&buffer[..end]) {
                let start = i + marker.needle().len();
                let text = &buffer[start..end.min(start + 64 + suffix.len())];
                if let Some(len) = memchr::memmem::find(text, suffix)
                    && let Ok(value) = std::str::from_utf8(&text[..len])
                    && let Some(info) = VersionInfo::new(value, Source::Binary)
                {
                    return Some(info);
                }
            }
        }
        saved = end.min(OVERLAP);
        buffer.copy_within(end - saved..end, 0);
    }
}

#[derive(Clone, Eq, PartialEq)]
struct FileStamp {
    binary: PathBuf,
    len: u64,
    modified: SystemTime,
}

impl FileStamp {
    fn read(path: &Path) -> Result<Self> {
        let binary = native_path(path)?;
        let metadata = binary.metadata()?;
        ensure!(
            metadata.len() <= install::MAX_PROGRAM,
            "Olem 可执行文件超出大小限制"
        );
        Ok(Self {
            binary,
            len: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}

#[derive(Clone)]
pub(super) struct Cached {
    stamp: FileStamp,
    pub(super) info: Option<VersionInfo>,
}

pub(super) fn inspect(path: &Path, cached: Option<&Cached>) -> Option<Cached> {
    let stamp = FileStamp::read(path).ok()?;
    let cached = cached.filter(|entry| entry.stamp == stamp);
    if let Some(entry) = cached
        .filter(|entry| matches!(entry.info.as_ref().map(|v| v.source), Some(Source::Checked)))
    {
        return Some(entry.clone());
    }
    // npm 更新时可能只改动清单，重新检测时只复用未变程序的解析结果。
    let info = package_version(&stamp.binary).or_else(|| {
        if let Some(entry) = cached
            && !matches!(entry.info.as_ref().map(|v| v.source), Some(Source::Package))
        {
            return entry.info.clone();
        }
        binary_version(std::fs::File::open(&stamp.binary).ok()?)
    });
    Some(Cached { stamp, info })
}

fn parse_output(bytes: &[u8]) -> Result<VersionInfo> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.trim().strip_prefix("olem "))
        .and_then(|version| VersionInfo::new(version, Source::Checked))
        .context("程序没有返回有效的 Olem 版本号")
}

pub(super) async fn check(path: PathBuf) -> Result<(VersionInfo, Cached)> {
    let stamp = tokio::task::spawn_blocking(move || FileStamp::read(&path)).await??;
    let temp = tempfile::tempdir()?;
    let mut command = tokio::process::Command::new(&stamp.binary);
    command
        .arg("--version")
        .env_clear()
        .current_dir(temp.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        command.creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0);
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
    }
    let info = tokio::time::timeout(Duration::from_secs(5), async {
        let mut child = command
            .spawn()
            .context("无法启动所选 Olem，请检查文件和执行权限")?;
        let mut output = Vec::new();
        child
            .stdout
            .take()
            .context("无法读取程序输出")?
            .take(1025)
            .read_to_end(&mut output)
            .await?;
        ensure!(output.len() <= 1024, "Olem 版本信息过长");
        ensure!(
            child.wait().await?.success(),
            "无法获取版本，请确认选择的是 Olem 程序"
        );
        parse_output(&output)
    })
    .await
    .context("检查 Olem 版本超时，请重试")??;
    Ok((
        info.clone(),
        Cached {
            stamp,
            info: Some(info),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_only_olem_specific_versions_across_read_boundaries() {
        let mut binary = vec![0; 128 * 1024 - 20];
        binary.extend_from_slice(b"1.22.1 stage permanent self-contained olem binary (v0.1.16)\0");
        let info = binary_version(&binary[..]).unwrap();
        assert_eq!(info.version, "0.1.16");
        assert!(info.compatible);
        assert!(
            binary_version(&b"Staged Olem v0.2.0 binary at "[..])
                .unwrap()
                .compatible
        );
        assert!(binary_version(&b"dependency 0.1.16, Olem v0.1.14"[..]).is_none());
    }

    #[test]
    fn checks_stable_versions_using_the_installation_policy() {
        assert!(parse_output(b"olem 0.1.14\r\n").unwrap().compatible);
        assert!(parse_output(b"olem 0.2.0\n").unwrap().compatible);
        for text in ["olem 0.1.13", "olem 0.3.0", "olem 0.2.1-beta.1"] {
            assert!(!parse_output(text.as_bytes()).unwrap().compatible);
        }
        for text in ["other 0.1.16", "0.1.16", "olem 0.1.16\noutput", "olem vbad"] {
            assert!(parse_output(text.as_bytes()).is_err());
        }
    }
}
