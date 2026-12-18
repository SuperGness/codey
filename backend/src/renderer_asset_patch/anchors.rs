//! 渲染资产补丁的复合前置规则解析与预编译匹配器。
//!
//! JS 用 Wu-Manber 跳跃表同时筛选多条规则。CSS 规则少，按选择器范围查找。

use std::sync::Arc;

use crate::sha2::{Digest, Sha256};
use anyhow::{Context, Result, bail};
use memchr::memmem::Finder;
use serde::{Deserialize, Serialize};

pub(super) const PATCH_RULES_START: &str = "/*codey-renderer-patch-rules*/";
pub(super) const PATCH_RULES_END: &str = "/*end-codey-renderer-patch-rules*/";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum AssetRuleKind {
    #[default]
    Js,
    Css,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PatchAnchorRule {
    #[serde(default)]
    kind: AssetRuleKind,
    all_of: Vec<String>,
}

#[derive(Debug)]
struct CompiledRule {
    /// 最长字面量作为 Wu-Manber 主锚点，最大化跳跃步长并最小化桶碰撞。
    primary: Vec<u8>,
    /// 同一 `allOf` 规则下的其余必填字面量（仅当主锚点命中时验证）。
    rest: Vec<Finder<'static>>,
}

#[derive(Debug)]
struct WuManberRuleSet {
    rules: Vec<CompiledRule>,
    /// 最短主锚点长度 `m`；规则集为空或含 `< 3` 字节极短主锚点时为 0（退回 Finder）。
    min_primary_len: usize,
    /// 2 字节后缀跳跃表（64 KiB），单次查表最多跳过 `min_primary_len - 1` 字节。
    shift: Box<[u8; 65_536]>,
    /// 命中 `shift[h] == 0` 时的紧凑候选桶索引（CSR 布局，零运行时哈希查找）。
    bucket_offsets: Box<[u32; 65_537]>,
    bucket_rules: Vec<u16>,
    /// 退化回退路径（仅当规则数极少或存在 `< 3` 字节主锚点时使用）。
    fallback_finders: Vec<Finder<'static>>,
}

impl WuManberRuleSet {
    fn compile(raw_rules: Vec<Vec<Vec<u8>>>) -> Self {
        let mut rules = Vec::with_capacity(raw_rules.len());
        for mut literals in raw_rules {
            // 按长度降序排列：最长字面量作为主锚点，其余按最长优先验证。
            literals.sort_by_key(|b| std::cmp::Reverse(b.len()));
            let primary = literals.remove(0);
            let rest = literals
                .into_iter()
                .map(|lit| Finder::new(&lit).into_owned())
                .collect();
            rules.push(CompiledRule { primary, rest });
        }
        let fallback_finders = rules
            .iter()
            .map(|rule| Finder::new(&rule.primary).into_owned())
            .collect();
        let min_primary_len = rules.iter().map(|r| r.primary.len()).min().unwrap_or(0);
        // 规则数少或主锚点过短时直接用 SIMD Finder 更快。
        if rules.len() <= 4 || min_primary_len < 3 || rules.len() > u16::MAX as usize {
            return Self {
                rules,
                min_primary_len: 0,
                shift: Box::new([0u8; 65_536]),
                bucket_offsets: Box::new([0u32; 65_537]),
                bucket_rules: Vec::new(),
                fallback_finders,
            };
        }
        let m = min_primary_len.min(255);
        let default_shift = (m - 1) as u8;
        let mut shift = Box::new([default_shift; 65_536]);
        let mut counts = vec![0u32; 65_536];
        for rule in &rules {
            let prefix = &rule.primary[..m];
            for j in 0..(m - 1) {
                let h = usize::from(prefix[j]) | (usize::from(prefix[j + 1]) << 8);
                let dist = (m - 2 - j) as u8;
                if dist < shift[h] {
                    shift[h] = dist;
                }
            }
            let tail_h = usize::from(prefix[m - 2]) | (usize::from(prefix[m - 1]) << 8);
            counts[tail_h] += 1;
        }
        let mut bucket_offsets = Box::new([0u32; 65_537]);
        let mut total = 0u32;
        for h in 0..65_536 {
            bucket_offsets[h] = total;
            total += counts[h];
        }
        bucket_offsets[65_536] = total;
        let mut bucket_rules = vec![0u16; total as usize];
        let mut cursor = vec![0u32; 65_536];
        cursor.copy_from_slice(&bucket_offsets[..65_536]);
        for (rule_idx, rule) in rules.iter().enumerate() {
            let prefix = &rule.primary[..m];
            let tail_h = usize::from(prefix[m - 2]) | (usize::from(prefix[m - 1]) << 8);
            let slot = cursor[tail_h] as usize;
            bucket_rules[slot] = rule_idx as u16;
            cursor[tail_h] += 1;
        }
        Self {
            rules,
            min_primary_len: m,
            shift,
            bucket_offsets,
            bucket_rules,
            fallback_finders,
        }
    }

    fn matches(&self, bytes: &[u8]) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let m = self.min_primary_len;
        if m == 0 {
            return self.rules.iter().zip(self.fallback_finders.iter()).any(
                |(rule, primary_finder)| {
                    primary_finder.find(bytes).is_some()
                        && rule.rest.iter().all(|finder| finder.find(bytes).is_some())
                },
            );
        }
        if bytes.len() < m {
            return false;
        }
        let shift = &*self.shift;
        let offsets = &*self.bucket_offsets;
        let bucket_rules = &self.bucket_rules;
        let len = bytes.len();
        let mut i = m - 1;
        while i < len {
            let h = usize::from(bytes[i - 1]) | (usize::from(bytes[i]) << 8);
            let step = usize::from(shift[h]);
            if step > 0 {
                i += step;
                continue;
            }
            let start = i + 1 - m;
            let b_start = offsets[h] as usize;
            let b_end = offsets[h + 1] as usize;
            for &rule_idx in &bucket_rules[b_start..b_end] {
                let rule = &self.rules[usize::from(rule_idx)];
                let pat = &rule.primary;
                if start + pat.len() <= len
                    && &bytes[start..start + pat.len()] == pat.as_slice()
                    && rule.rest.iter().all(|finder| finder.find(bytes).is_some())
                {
                    return true;
                }
            }
            i += 1;
        }
        false
    }
}

#[derive(Debug)]
struct CompiledMatcher {
    js_rules: WuManberRuleSet,
    css_rules: Vec<Vec<Finder<'static>>>,
    digest_hex: String,
}

/// 复合前置字面量匹配器：JS 规则集使用 Wu-Manber 单趟 2 字节跳跃表预筛，
/// 每条规则内所有字面量同时出现才命中对应资产。
#[derive(Clone, Debug)]
pub(crate) struct PatchAnchorMatcher {
    inner: Arc<CompiledMatcher>,
}

impl PatchAnchorMatcher {
    /// 解析 `renderer_asset_patch.js` 内置的复合规则表并预编译查找器。
    pub(crate) fn for_script(script: &str) -> Result<Self> {
        let start = script
            .find(PATCH_RULES_START)
            .context("缺少复合前置规则表起始标记")?
            + PATCH_RULES_START.len();
        let end = start
            + script[start..]
                .find(PATCH_RULES_END)
                .context("缺少复合前置规则表结束标记")?;
        let raw_rules: Vec<PatchAnchorRule> = serde_json::from_str(&script[start..end])
            .context("复合前置规则表不是有效 JSON 数组")?;
        if raw_rules.is_empty() {
            bail!("复合前置规则表不能为空");
        }
        let mut js_raw = Vec::new();
        let mut css_rules = Vec::new();
        for rule in &raw_rules {
            if rule.all_of.is_empty() || rule.all_of.iter().any(String::is_empty) {
                bail!("复合前置规则的 allOf 不能为空，也不能含空字符串");
            }
            match rule.kind {
                AssetRuleKind::Js => js_raw.push(
                    rule.all_of
                        .iter()
                        .map(|lit| lit.as_bytes().to_vec())
                        .collect(),
                ),
                AssetRuleKind::Css => css_rules.push(
                    rule.all_of
                        .iter()
                        .map(|lit| Finder::new(lit).into_owned())
                        .collect(),
                ),
            }
        }
        let encoded = serde_json::to_vec(&raw_rules).unwrap_or_default();
        let digest = Sha256::digest(&encoded);
        let mut digest_hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut digest_hex, "{byte:02x}");
        }
        Ok(Self {
            inner: Arc::new(CompiledMatcher {
                js_rules: WuManberRuleSet::compile(js_raw),
                css_rules,
                digest_hex,
            }),
        })
    }

    pub(crate) fn matches_js_bytes(&self, bytes: &[u8]) -> bool {
        self.inner.js_rules.matches(bytes)
    }

    pub(crate) fn matches_css_bytes(&self, bytes: &[u8]) -> bool {
        // 与脚本中选择器的边界一致。窗口类型和 :hover 分属两条规则时无需拦截整份样式表。
        self.inner.css_rules.iter().any(|rule| {
            let (primary, rest) = rule.split_first().expect("已校验 CSS 规则非空");
            if rest.is_empty() {
                return primary.find(bytes).is_some();
            }
            primary.find_iter(bytes).any(|at| {
                let start = memchr::memrchr3(b'{', b'}', b';', &bytes[..at]).map_or(0, |i| i + 1);
                let end =
                    memchr::memchr3(b'{', b'}', b';', &bytes[at..]).map_or(bytes.len(), |i| at + i);
                rest.iter()
                    .all(|finder| finder.find(&bytes[start..end]).is_some())
            })
        })
    }

    pub(crate) fn matches_asset_bytes(&self, is_css: bool, bytes: &[u8]) -> bool {
        if is_css {
            self.matches_css_bytes(bytes)
        } else {
            self.matches_js_bytes(bytes)
        }
    }

    pub(crate) fn matches_asset(&self, url_or_path: &str, source: &str) -> bool {
        let path = url_or_path.split(['?', '#']).next().unwrap_or(url_or_path);
        let is_css = path.len() >= 4 && path[path.len() - 4..].eq_ignore_ascii_case(".css");
        self.matches_asset_bytes(is_css, source.as_bytes())
    }

    #[cfg(test)]
    pub(crate) fn matches(&self, source: &str) -> bool {
        self.matches_js_bytes(source.as_bytes())
    }

    /// 规则集合的 SHA-256 摘要，规则变化时令离线扫描缓存失效。
    pub(crate) fn digest_hex(&self) -> &str {
        &self.inner.digest_hex
    }
}

#[cfg(test)]
mod bench_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore = "opt-in Wu-Manber vs 43-pass Finder asset prefilter microbenchmark"]
    fn renderer_asset_prefilter_microbenchmark() {
        let script = crate::renderer_asset_patch::renderer_asset_patch_document_script();
        let matcher = PatchAnchorMatcher::for_script(script).unwrap();

        // 构造 43 趟旧版 Finder 作为同一数据上的对照基线。
        let start = script.find(PATCH_RULES_START).unwrap() + PATCH_RULES_START.len();
        let end = start + script[start..].find(PATCH_RULES_END).unwrap();
        let raw_rules: Vec<PatchAnchorRule> = serde_json::from_str(&script[start..end]).unwrap();
        let legacy_rules: Vec<Vec<Finder<'static>>> = raw_rules
            .iter()
            .filter(|r| r.kind == AssetRuleKind::Js)
            .map(|r| {
                r.all_of
                    .iter()
                    .map(|s| Finder::new(s.as_bytes()).into_owned())
                    .collect()
            })
            .collect();

        // 模拟 200 个真实大小的未命中 rspack JS chunk（共 20 MiB）。
        let chunk_unit = b"export const chunkModule=(e,t,n)=>{const r=e.map((i)=>({id:i.id,label:i.title,active:!1}));return r.filter(Boolean).join(\",\")};\n";
        let mut chunk = Vec::with_capacity(100 * 1024);
        while chunk.len() < 100 * 1024 {
            chunk.extend_from_slice(chunk_unit);
        }
        let chunks = 200usize;

        let t0 = Instant::now();
        let mut legacy_hits = 0usize;
        for _ in 0..chunks {
            let hit = legacy_rules.iter().any(|r| {
                r.iter()
                    .all(|f| f.find(std::hint::black_box(&chunk)).is_some())
            });
            legacy_hits += usize::from(hit);
        }
        let legacy_us = t0.elapsed().as_secs_f64() * 1_000_000.0;

        let t1 = Instant::now();
        let mut wm_hits = 0usize;
        for _ in 0..chunks {
            let hit = matcher.matches_js_bytes(std::hint::black_box(&chunk));
            wm_hits += usize::from(hit);
        }
        let wm_us = t1.elapsed().as_secs_f64() * 1_000_000.0;
        assert_eq!(legacy_hits, 0);
        assert_eq!(wm_hits, 0);
        println!(
            "ASSET_PREFILTER_BENCH legacy_43pass_us={legacy_us:.1} wumanber_1pass_us={wm_us:.1} speedup={:.2}x",
            legacy_us / wm_us.max(0.1)
        );
    }
}
