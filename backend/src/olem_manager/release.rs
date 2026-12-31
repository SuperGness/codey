use super::{Compatibility, policy};
use crate::semver::Version;
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, StatusCode, Url, header::HeaderMap, redirect::Policy};
use serde::Deserialize;
use std::time::Duration;

const LATEST: &str = "https://github.com/SuperGness/olem/releases/latest";
const TAG: &str = "https://github.com/SuperGness/olem/releases/tag/v";
const RELEASES: &str = "https://api.github.com/repos/SuperGness/olem/releases";
const ASSETS: &str = "https://github.com/SuperGness/olem/releases/download";
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;

pub(super) fn target() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("aarch64-apple-darwin.tar.gz"),
        ("macos", "x86_64") => Some("x86_64-apple-darwin.tar.gz"),
        ("windows", "x86_64") => Some("x86_64-pc-windows-msvc.zip"),
        ("windows", "aarch64") => Some("aarch64-pc-windows-msvc.zip"),
        _ => None,
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Candidate {
    pub version: Version,
    pub size: Option<u64>,
    pub sha256: String,
    pub target: &'static str,
}

impl Compatibility {
    pub(super) fn version(&self, text: &str) -> Option<Version> {
        let v = Version::parse(text).ok()?;
        (v.pre.is_empty() && !text.contains('+') && v >= self.minimum && v < self.before)
            .then_some(v)
    }
}

fn choose(releases: Vec<Release>, target: &'static str) -> Result<Option<Candidate>> {
    let best = releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let v = policy().version(r.tag_name.strip_prefix('v')?)?;
            let name = format!("olem-{}-{target}", r.tag_name);
            Some((v, r.assets.into_iter().find(|a| a.name == name)?))
        })
        .max_by(|a, b| a.0.cmp(&b.0));
    let Some((version, asset)) = best else {
        return Ok(None);
    };
    ensure!(
        (1..=MAX_ARCHIVE).contains(&asset.size),
        "Olem 发布包大小异常"
    );
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|s| valid_digest(s))
        .context("GitHub 未提供有效的 Olem 发布包 SHA-256")?
        .to_ascii_lowercase();
    Ok(Some(Candidate {
        version,
        size: Some(asset.size),
        sha256,
        target,
    }))
}

fn allowed_redirect(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "api.github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}

// 每轮主动检查才创建客户端，使用当时的系统代理。下载地址只从固定仓库和已校验的版本组成。
pub(super) async fn client() -> Result<Client> {
    tokio::task::spawn_blocking(|| {
        Client::builder()
            .user_agent(concat!("Codey/", env!("CARGO_PKG_VERSION")))
            .https_only(true)
            .connect_timeout(Duration::from_secs(8))
            .redirect(Policy::custom(|attempt| {
                if attempt
                    .previous()
                    .last()
                    .is_some_and(|url| url.as_str() == LATEST)
                {
                    // 只读取版本重定向，不拉取发布页 HTML。
                    attempt.stop()
                } else if attempt.previous().len() < 5 && allowed_redirect(attempt.url()) {
                    attempt.follow()
                } else {
                    attempt.error("Olem 下载重定向无效")
                }
            }))
            .build()
    })
    .await?
    .context("初始化 Olem 下载客户端失败")
}

fn check_release_response(status: StatusCode, headers: &HeaderMap, now: u64) -> Result<()> {
    if status.is_success() {
        return Ok(());
    }
    let seconds = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u64>().ok();
    let retry = seconds("retry-after");
    if status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (seconds("x-ratelimit-remaining") == Some(0) || retry.is_some()))
    {
        let wait = retry.or_else(|| seconds("x-ratelimit-reset")?.checked_sub(now));
        if let Some(delay) = wait.filter(|s| *s > 0) {
            bail!(
                "GitHub 请求已达限额，请约 {} 分钟后重试",
                delay.div_ceil(60)
            );
        }
        bail!("GitHub 请求已达限额，请稍后重试");
    }
    bail!("检查 Olem 更新失败，GitHub 返回 {status}")
}

fn stable_tag(location: &str) -> Result<Option<Version>> {
    let tag = location
        .strip_prefix(TAG)
        .context("Olem 最新版本重定向不是官方发布标签")?;
    Ok(policy().version(tag))
}

// GitHub 的稳定发布页与官方安装脚本使用相同入口，无需 REST API 配额。
pub(super) async fn latest_tag(client: &Client) -> Result<Option<Version>> {
    let response = client
        .head(LATEST)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .context("连接 GitHub 发布服务失败")?;
    match response.status() {
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => Ok(None),
        status if status.is_redirection() => {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .context("GitHub 未返回 Olem 发布标签")?
                .to_str()?;
            stable_tag(location)
        }
        status => {
            check_release_response(status, response.headers(), crate::fs_util::timestamp_secs())?;
            bail!("GitHub 未返回 Olem 最新版本重定向")
        }
    }
}

fn checksum(bytes: &[u8], filename: &str) -> Result<String> {
    let text = std::str::from_utf8(bytes).context("Olem 校验文件编码无效")?;
    let mut fields = text.split_ascii_whitespace();
    let digest = fields.next().context("Olem 校验文件为空")?;
    let file = fields.next().context("Olem 校验文件缺少文件名")?;
    ensure!(
        file.strip_prefix('*').unwrap_or(file) == filename && fields.next().is_none(),
        "Olem 校验文件与当前版本或平台不符"
    );
    ensure!(valid_digest(digest), "Olem 发布包 SHA-256 格式无效");
    Ok(digest.to_ascii_lowercase())
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(super) async fn resolve(
    client: &Client,
    target: &'static str,
    tag: Option<Version>,
) -> Result<Candidate> {
    if let Some(version) = tag {
        let file = format!("olem-v{version}-{target}");
        let response = client
            .get(format!("{ASSETS}/v{version}/{file}.sha256"))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("连接 Olem 校验文件下载服务失败")?;
        if response.status() != StatusCode::NOT_FOUND {
            check_release_response(
                response.status(),
                response.headers(),
                crate::fs_util::timestamp_secs(),
            )?;
            let data =
                crate::http_response::read_bounded_body(response, 4096, "Olem 校验文件").await?;
            return Ok(Candidate {
                version,
                size: None,
                sha256: checksum(&data, &file)?,
                target,
            });
        }
    }
    // 仅在最新正式版不适用或缺少发布文件时，查询含平台信息的历史版本列表。
    compatible_release(client, target).await
}

async fn compatible_release(client: &Client, target: &'static str) -> Result<Candidate> {
    for page in 1..=10 {
        let response = client
            .get(format!("{RELEASES}?per_page=30&page={page}"))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .context("连接 GitHub 发布服务失败")?;
        check_release_response(
            response.status(),
            response.headers(),
            crate::fs_util::timestamp_secs(),
        )?;
        let next = response
            .headers()
            .get("link")
            .and_then(|h| h.to_str().ok())
            .is_some_and(|s| s.contains("rel=\"next\""));
        let data =
            crate::http_response::read_bounded_body(response, 4 * 1024 * 1024, "Olem 发布信息")
                .await?;
        let releases = serde_json::from_slice(&data).context("无法解析 GitHub 的 Olem 发布信息")?;
        if let Some(candidate) = choose(releases, target)? {
            return Ok(candidate);
        }
        if !next {
            break;
        }
    }
    bail!("没有适用于当前平台和 Codey 版本的 Olem 正式版")
}

pub(super) async fn download(
    client: &Client,
    candidate: &Candidate,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<u8>> {
    let version = &candidate.version;
    let url = format!("{ASSETS}/v{version}/olem-v{version}-{}", candidate.target);
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(120))
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("连接 Olem 下载服务失败")?;
    ensure!(
        response.status().is_success(),
        "下载 Olem 失败，GitHub 返回 {}",
        response.status()
    );
    let size = download_size(candidate.size, response.content_length())?;
    progress(0, size);
    let mut bytes = Vec::with_capacity(size.unwrap_or_default() as usize);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)
        .context("Olem 下载中断")?
    {
        ensure!(
            (bytes.len() + chunk.len()) as u64 <= size.unwrap_or(MAX_ARCHIVE),
            "Olem 发布包超出大小限制"
        );
        bytes.extend_from_slice(&chunk);
        progress(bytes.len() as u64, size);
    }
    let received = bytes.len() as u64;
    ensure!(
        received > 0 && size.is_none_or(|n| n == received),
        "Olem 下载不完整"
    );
    if size.is_none() {
        progress(received, Some(received));
    }
    Ok(bytes)
}

fn download_size(published: Option<u64>, content_length: Option<u64>) -> Result<Option<u64>> {
    // 分块响应可能没有 Content-Length，仍逐块限制总量，解压前必须验证完整摘要。
    let size = published.or(content_length);
    ensure!(
        size.is_none_or(|n| (1..=MAX_ARCHIVE).contains(&n)),
        "Olem 发布包大小异常"
    );
    ensure!(
        content_length.is_none() || content_length == size,
        "Olem 下载大小与发布信息不符"
    );
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn latest_redirect_only_accepts_compatible_official_tags() {
        assert_eq!(
            stable_tag(&format!("{TAG}0.1.14"))
                .unwrap()
                .unwrap()
                .to_string(),
            "0.1.14"
        );
        assert!(stable_tag(&format!("{TAG}0.2.0")).unwrap().is_some());
        for tag in [
            "0.1.13",
            "0.3.0",
            "0.1.16-beta.1",
            "0.1.14+build",
            "0.1.14/extra",
        ] {
            assert!(stable_tag(&format!("{TAG}{tag}")).unwrap().is_none());
        }
        assert!(stable_tag("https://github.com/other/olem/releases/tag/v0.1.14").is_err());
        assert!(
            stable_tag("https://github.com.example.com/SuperGness/olem/releases/tag/v0.1.14")
                .is_err()
        );
    }

    #[test]
    fn checksum_binds_the_exact_platform_and_version() {
        let hash = "Ab".repeat(32);
        let mac = "olem-v0.1.14-aarch64-apple-darwin.tar.gz";
        let win = "olem-v0.1.14-x86_64-pc-windows-msvc.zip";
        for (name, separator) in [(mac, "  "), (win, " *")] {
            let line = format!("{hash}{separator}{name}\r\n");
            assert_eq!(
                checksum(line.as_bytes(), name).unwrap(),
                hash.to_lowercase()
            );
        }
        for invalid in [
            format!("{hash}  {win}"),
            format!("{hash}  {}", mac.replace("0.1.14", "0.1.15")),
            format!("{hash}  {mac}\n{hash}  {mac}"),
            format!("{}  {mac}", "g".repeat(64)),
            format!("deadbeef  {mac}"),
            hash,
        ] {
            assert!(checksum(invalid.as_bytes(), mac).is_err());
        }
    }

    #[test]
    fn direct_and_api_downloads_have_the_same_size_limits() {
        assert_eq!(download_size(None, Some(123)).unwrap(), Some(123));
        assert_eq!(download_size(Some(123), None).unwrap(), Some(123));
        assert_eq!(download_size(None, None).unwrap(), None);
        assert!(download_size(Some(123), Some(321)).is_err());
        assert!(download_size(None, Some(0)).is_err());
        assert!(download_size(None, Some(MAX_ARCHIVE + 1)).is_err());
    }

    #[test]
    fn explains_github_rate_limits_without_mislabeling_forbidden_responses() {
        let mut headers = HeaderMap::new();
        let error = |status, headers: &HeaderMap| {
            check_release_response(status, headers, 100)
                .unwrap_err()
                .to_string()
        };
        assert!(error(StatusCode::FORBIDDEN, &headers).contains("403"));
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        headers.insert("x-ratelimit-reset", "167".parse().unwrap());
        assert!(error(StatusCode::FORBIDDEN, &headers).contains("2 分钟"));
        headers.insert("retry-after", "15".parse().unwrap());
        assert!(error(StatusCode::TOO_MANY_REQUESTS, &headers).contains("1 分钟"));
        assert!(check_release_response(StatusCode::OK, &headers, 100).is_ok());
    }

    #[test]
    fn selects_latest_compatible_stable_asset_and_rejects_bad_digests() {
        let target = "aarch64-apple-darwin.tar.gz";
        let entry = |version: &str| {
            json!({"tag_name":format!("v{version}"),"draft":false,"prerelease":false,"assets":[{
                "name":format!("olem-v{version}-{target}"),"digest":format!("sha256:{}","a".repeat(64)),"size":100
            }]})
        };
        let mut list = [
            "0.1.14",
            "0.2.0",
            "0.3.0",
            "0.1.23",
            "0.1.25-beta.2",
            "0.1.13",
            "0.1.29",
            "0.1.31",
            "0.1.20",
        ]
        .map(entry);
        list[3]["prerelease"] = json!(true);
        list[6]["draft"] = json!(true);
        list[7]["assets"] = json!([]);
        let parse = |v: &[_]| serde_json::from_value(json!(v)).unwrap();
        assert_eq!(
            choose(parse(&list), target)
                .unwrap()
                .unwrap()
                .version
                .to_string(),
            "0.2.0"
        );
        assert!(
            choose(parse(&list), "different-platform")
                .unwrap()
                .is_none()
        );
        list[1]["assets"][0]["digest"] = json!(null);
        assert!(choose(parse(&list), target).is_err());
        assert!(policy().version("0.1.13").is_none());
        assert!(!allowed_redirect(
            &Url::parse("https://github.com.example.org/download").unwrap()
        ));
        assert!(!allowed_redirect(
            &Url::parse("http://github.com/download").unwrap()
        ));
    }
}
