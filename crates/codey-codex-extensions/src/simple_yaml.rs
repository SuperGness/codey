//! 纯标准库受限 YAML 子集解析器（替代已弃用且含 C 转译 unsafe-libyaml 的 serde_yaml）。
//! 支持 SKILL.md 元数据头与 `agents/openai.yaml` 所需的嵌套映射、序列、块标量与引号转义，
//! 原生拒绝标签/锚点/别名等任意对象图语法。

use anyhow::{Result, bail, ensure};
use serde_json::{Map, Number, Value};

#[derive(Debug)]
struct Line<'a> {
    indent: usize,
    raw: &'a str,
    trimmed: &'a str,
}

pub(crate) fn parse_yaml_to_json(input: &str) -> Result<Value> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut lines = Vec::new();
    for raw in input.lines() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let indent = raw.bytes().take_while(|&b| b == b' ').count();
        ensure!(
            !raw[..indent].contains('\t') && raw.as_bytes().get(indent).is_none_or(|&b| b != b'\t'),
            "YAML 缩进不支持制表符"
        );
        let trimmed = raw[indent..].trim_end();
        lines.push(Line {
            indent,
            raw,
            trimmed,
        });
    }
    let mut idx = 0;
    skip_blank_and_comments(&lines, &mut idx);
    if idx >= lines.len() {
        return Ok(Value::Null);
    }
    let min_indent = lines[idx].indent;
    let value = parse_node(&lines, &mut idx, min_indent)?;
    skip_blank_and_comments(&lines, &mut idx);
    ensure!(idx >= lines.len(), "YAML 包含无法归属的尾部内容");
    Ok(value)
}

fn skip_blank_and_comments(lines: &[Line<'_>], idx: &mut usize) {
    while *idx < lines.len() {
        let t = lines[*idx].trimmed;
        if t.is_empty() || t.starts_with('#') || t == "---" || t == "..." {
            *idx += 1;
        } else {
            break;
        }
    }
}

fn parse_node(lines: &[Line<'_>], idx: &mut usize, expected_indent: usize) -> Result<Value> {
    skip_blank_and_comments(lines, idx);
    if *idx >= lines.len() || lines[*idx].indent < expected_indent {
        return Ok(Value::Null);
    }
    let trimmed = lines[*idx].trimmed;
    if trimmed == "-" || trimmed.starts_with("- ") {
        parse_sequence(lines, idx, lines[*idx].indent)
    } else if split_mapping_entry(trimmed).is_some() {
        parse_mapping(lines, idx, lines[*idx].indent)
    } else {
        let val = parse_scalar(trimmed)?;
        *idx += 1;
        Ok(val)
    }
}

fn parse_sequence(lines: &[Line<'_>], idx: &mut usize, seq_indent: usize) -> Result<Value> {
    let mut items = Vec::new();
    loop {
        skip_blank_and_comments(lines, idx);
        if *idx >= lines.len() || lines[*idx].indent != seq_indent {
            break;
        }
        let trimmed = lines[*idx].trimmed;
        let rest = if trimmed == "-" {
            ""
        } else if let Some(after) = trimmed.strip_prefix("- ") {
            after
        } else {
            break;
        };
        let rest_trimmed = rest.trim_start();
        let rest_indent = seq_indent + 2 + (rest.len() - rest_trimmed.len());
        *idx += 1;
        if rest_trimmed.is_empty() || rest_trimmed.starts_with('#') {
            skip_blank_and_comments(lines, idx);
            if *idx < lines.len() && lines[*idx].indent > seq_indent {
                let child_indent = lines[*idx].indent;
                items.push(parse_node(lines, idx, child_indent)?);
            } else {
                items.push(Value::Null);
            }
        } else if let Some((k, v)) = split_mapping_entry(rest_trimmed) {
            let mut map = Map::new();
            let first_val = parse_mapping_value(lines, idx, rest_indent, v)?;
            map.insert(parse_key(k)?, first_val);
            parse_mapping_into(lines, idx, rest_indent, &mut map)?;
            items.push(Value::Object(map));
        } else if is_block_scalar_header(rest_trimmed) {
            items.push(Value::String(parse_block_scalar(
                lines,
                idx,
                seq_indent,
                rest_trimmed,
            )?));
        } else {
            items.push(parse_scalar(rest_trimmed)?);
        }
    }
    Ok(Value::Array(items))
}

fn parse_mapping(lines: &[Line<'_>], idx: &mut usize, map_indent: usize) -> Result<Value> {
    let mut map = Map::new();
    parse_mapping_into(lines, idx, map_indent, &mut map)?;
    Ok(Value::Object(map))
}

fn parse_mapping_into(
    lines: &[Line<'_>],
    idx: &mut usize,
    map_indent: usize,
    map: &mut Map<String, Value>,
) -> Result<()> {
    loop {
        skip_blank_and_comments(lines, idx);
        if *idx >= lines.len() || lines[*idx].indent != map_indent {
            break;
        }
        let trimmed = lines[*idx].trimmed;
        if trimmed == "-" || trimmed.starts_with("- ") {
            break;
        }
        let Some((key_raw, val_raw)) = split_mapping_entry(trimmed) else {
            bail!("YAML 映射行缺少冒号分隔符：{trimmed}");
        };
        let key = parse_key(key_raw)?;
        *idx += 1;
        let value = parse_mapping_value(lines, idx, map_indent, val_raw)?;
        map.insert(key, value);
    }
    Ok(())
}

fn parse_mapping_value(
    lines: &[Line<'_>],
    idx: &mut usize,
    parent_indent: usize,
    val_raw: &str,
) -> Result<Value> {
    let val_trimmed = val_raw.trim();
    if val_trimmed.is_empty() || val_trimmed.starts_with('#') {
        skip_blank_and_comments(lines, idx);
        if *idx < lines.len() {
            let next_indent = lines[*idx].indent;
            let next_is_seq = lines[*idx].trimmed == "-" || lines[*idx].trimmed.starts_with("- ");
            if next_indent > parent_indent || (next_indent == parent_indent && next_is_seq) {
                return parse_node(lines, idx, next_indent);
            }
        }
        return Ok(Value::Null);
    }
    if is_block_scalar_header(val_trimmed) {
        return Ok(Value::String(parse_block_scalar(
            lines,
            idx,
            parent_indent,
            val_trimmed,
        )?));
    }
    parse_scalar(val_trimmed)
}

fn is_block_scalar_header(s: &str) -> bool {
    let s = strip_inline_comment(s).trim();
    matches!(s, "|" | "|-" | "|+" | ">" | ">-" | ">+")
}

fn parse_block_scalar(
    lines: &[Line<'_>],
    idx: &mut usize,
    parent_indent: usize,
    header: &str,
) -> Result<String> {
    let header = strip_inline_comment(header).trim();
    let folded = header.starts_with('>');
    let chomp = if header.ends_with('-') {
        '-'
    } else if header.ends_with('+') {
        '+'
    } else {
        ' '
    };
    let mut block_indent: Option<usize> = None;
    let mut collected: Vec<&str> = Vec::new();
    while *idx < lines.len() {
        let line = &lines[*idx];
        if line.trimmed.is_empty() {
            collected.push("");
            *idx += 1;
            continue;
        }
        if line.indent <= parent_indent {
            break;
        }
        let indent = *block_indent.get_or_insert(line.indent);
        if line.indent < indent {
            break;
        }
        let content = line.raw.get(indent..).unwrap_or("");
        collected.push(content);
        *idx += 1;
    }
    let mut trailing_empty = 0usize;
    while collected.last().is_some_and(|s| s.is_empty()) {
        collected.pop();
        trailing_empty += 1;
    }
    let mut out = String::new();
    if folded {
        for (i, line) in collected.iter().enumerate() {
            if i > 0 {
                if line.is_empty() || collected[i - 1].is_empty() {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
            }
            out.push_str(line);
        }
    } else {
        out = collected.join("\n");
    }
    match chomp {
        '-' => {}
        '+' => {
            if !out.is_empty() || trailing_empty > 0 {
                out.push('\n');
                for _ in 0..trailing_empty {
                    out.push('\n');
                }
            }
        }
        _ => {
            if !out.is_empty() {
                out.push('\n');
            }
        }
    }
    Ok(out)
}

fn split_mapping_entry(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            continue;
        }
        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => return None,
            b':' => {
                let next = bytes.get(i + 1);
                if next.is_none_or(u8::is_ascii_whitespace) {
                    let key = s[..i].trim();
                    if key.is_empty() {
                        return None;
                    }
                    let val = s.get(i + 1..).unwrap_or("");
                    return Some((key, val));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_key(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('"') {
        parse_double_quoted(trimmed)
    } else if trimmed.starts_with('\'') {
        parse_single_quoted(trimmed)
    } else {
        ensure!(
            !trimmed.starts_with(['!', '&', '*']),
            "YAML 键不支持标签、锚点或别名"
        );
        Ok(trimmed.to_string())
    }
}

fn parse_scalar(raw: &str) -> Result<Value> {
    let s = strip_inline_comment(raw).trim();
    if s.is_empty() || matches!(s, "null" | "Null" | "NULL" | "~") {
        return Ok(Value::Null);
    }
    ensure!(
        !s.starts_with(['!', '&', '*']),
        "YAML 标量不支持标签、锚点或别名"
    );
    if s.starts_with('"') {
        return Ok(Value::String(parse_double_quoted(s)?));
    }
    if s.starts_with('\'') {
        return Ok(Value::String(parse_single_quoted(s)?));
    }
    if s == "[]" {
        return Ok(Value::Array(Vec::new()));
    }
    if s == "{}" {
        return Ok(Value::Object(Map::new()));
    }
    if s.starts_with('[') && s.ends_with(']') {
        return parse_flow_array(&s[1..s.len() - 1]);
    }
    if s.starts_with('{') && s.ends_with('}') {
        return serde_json::from_str(s).or_else(|_| bail!("不支持的 YAML 内联对象语法：{s}"));
    }
    ensure!(!s.starts_with(['[', '{']), "YAML 流式集合未闭合：{s}");
    if matches!(s, "true" | "True" | "TRUE") {
        return Ok(Value::Bool(true));
    }
    if matches!(s, "false" | "False" | "FALSE") {
        return Ok(Value::Bool(false));
    }
    if let Ok(n) = s.parse::<i64>() {
        return Ok(Value::Number(Number::from(n)));
    }
    if let Ok(n) = s.parse::<u64>() {
        return Ok(Value::Number(Number::from(n)));
    }
    if s.contains('.')
        && let Ok(f) = s.parse::<f64>()
        && f.is_finite()
        && let Some(num) = Number::from_f64(f)
    {
        return Ok(Value::Number(num));
    }
    Ok(Value::String(s.to_string()))
}

fn parse_flow_array(inner: &str) -> Result<Value> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_double {
            current.push(ch);
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            current.push(ch);
            if ch == '\'' {
                in_single = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_double = true;
                current.push(ch);
            }
            '\'' => {
                in_single = true;
                current.push(ch);
            }
            ',' => {
                if !current.trim().is_empty() {
                    items.push(parse_scalar(&current)?);
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    ensure!(!in_single && !in_double, "YAML 流式数组引号未闭合");
    if !current.trim().is_empty() {
        items.push(parse_scalar(&current)?);
    }
    Ok(Value::Array(items))
}

fn strip_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_double = false;
            }
            continue;
        }
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            continue;
        }
        match b {
            b'"' => in_double = true,
            b'\'' => in_single = true,
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => return &s[..i],
            _ => {}
        }
    }
    s
}

fn parse_double_quoted(s: &str) -> Result<String> {
    ensure!(
        s.len() >= 2 && s.starts_with('"') && s.ends_with('"'),
        "双引号字符串未闭合"
    );
    serde_json::from_str::<String>(s).map_err(|e| anyhow::anyhow!("双引号 YAML 字符串无效: {e}"))
}

fn parse_single_quoted(s: &str) -> Result<String> {
    ensure!(
        s.len() >= 2 && s.starts_with('\'') && s.ends_with('\''),
        "单引号字符串未闭合"
    );
    let inner = &s[1..s.len() - 1];
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' {
            ensure!(chars.next() == Some('\''), "单引号字符串包含未转义的单引号");
            out.push('\'');
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}
