use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeepLinkTarget {
    pub path: PathBuf,
    pub page: Option<usize>,
    pub nameddest: Option<String>,
}

/// Percent-encode using RFC 3986 unreserved characters only (`A-Za-z0-9-._~`).
/// Encoding brackets, parentheses, spaces, `#`, `+`, and non-ASCII bytes ensures
/// links remain intact inside Markdown `[text](url)` and Windows URL parsers.
pub fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(hex_upper(b >> 4));
            out.push(hex_upper(b & 0x0F));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => (b'0' + nibble) as char,
        10..=15 => (b'A' + (nibble - 10)) as char,
        _ => '0',
    }
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode UTF-8 sequences without converting `+` to space, keeping `+` in file names safe.
pub fn percent_decode(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("不完整的百分号编码".into());
            }
            let hi = from_hex(bytes[i + 1]).ok_or_else(|| "无效的百分号编码".to_string())?;
            let lo = from_hex(bytes[i + 2]).ok_or_else(|| "无效的百分号编码".to_string())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "链接包含无效的 UTF-8 字节序列".to_string())
}

/// Build canonical deep link URI: `pdfcraft://open?file=<encoded>&page=<N>`
pub fn build_uri(path: &Path, page: usize) -> String {
    let page = page.max(1);
    let path_str = path.to_string_lossy();
    format!("pdfcraft://open?file={}&page={}", percent_encode(&path_str), page)
}

/// Build Markdown link: `[<escaped-stem> P.<page>](pdfcraft://open?file=...&page=<page>)`
pub fn build_markdown_link(path: &Path, page: usize) -> String {
    let page = page.max(1);
    let stem = path
        .file_stem()
        .or_else(|| path.file_name())
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "document".to_string());
    let escaped_stem = escape_markdown_text(&stem);
    let uri = build_uri(path, page);
    format!("[{escaped_stem} P.{page}]({uri})")
}

fn escape_markdown_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '[' | ']') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Parse a `pdfcraft://` deep link URI into a `DeepLinkTarget`.
/// Supports:
/// - `pdfcraft://open?file=...&page=N` (or `path=...`, optional `nameddest=...`)
/// - Shorthand `pdfcraft:///F:/foo/bar.pdf#page=N` or `pdfcraft://F:/foo/bar.pdf#page=N`
pub fn parse_uri(raw: &str) -> Result<DeepLinkTarget, String> {
    let trimmed = raw.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return Err("链接为空".into());
    }
    let colon_pos = trimmed.find(':').ok_or_else(|| "不是有效的协议链接".to_string())?;
    let scheme = &trimmed[..colon_pos];
    if !scheme.eq_ignore_ascii_case("pdfcraft") {
        return Err(format!("不支持的协议: {scheme}"));
    }
    let after_scheme = &trimmed[colon_pos + 1..];
    let rest = after_scheme
        .strip_prefix("//")
        .unwrap_or(after_scheme);

    // Split optional fragment `#...` (used in shorthand or trailing page parameter)
    let (before_frag, fragment) = match rest.split_once('#') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };

    // Split query `?`
    let (authority_and_path, query) = match before_frag.split_once('?') {
        Some((a, b)) => (a, Some(b)),
        None => (before_frag, None),
    };

    let authority_trimmed = authority_and_path.trim_end_matches('/');

    let mut file_value: Option<String> = None;
    let mut page: Option<usize> = None;
    let mut nameddest: Option<String> = None;

    if let Some(q) = query {
        for pair in q.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            if k.eq_ignore_ascii_case("file") || k.eq_ignore_ascii_case("path") {
                let decoded = percent_decode(v)?;
                if !decoded.is_empty() {
                    file_value = Some(decoded);
                }
            } else if k.eq_ignore_ascii_case("page") {
                if let Ok(p) = v.trim().parse::<usize>() {
                    if p >= 1 {
                        page = Some(p);
                    }
                }
            } else if k.eq_ignore_ascii_case("nameddest") {
                let decoded = percent_decode(v)?;
                if !decoded.is_empty() {
                    nameddest = Some(decoded);
                }
            }
        }
    }

    // Apply fragment if present (e.g. `#page=5`, `#nameddest=Intro`, `#intro`)
    if let Some(frag) = fragment.filter(|f| !f.is_empty()) {
        if !frag.contains('=') {
            if nameddest.is_none() {
                nameddest = Some(percent_decode(frag)?);
            }
        } else {
            for pair in frag.split(['&', '#']).filter(|p| !p.is_empty()) {
                if let Some((k, v)) = pair.split_once('=') {
                    if k.eq_ignore_ascii_case("page") {
                        if let Ok(p) = v.trim().parse::<usize>() {
                            if p >= 1 {
                                page = Some(p);
                            }
                        }
                    } else if k.eq_ignore_ascii_case("nameddest") {
                        let decoded = percent_decode(v)?;
                        if !decoded.is_empty() {
                            nameddest = Some(decoded);
                        }
                    }
                }
            }
        }
    }

    // If no query `file=` / `path=`, try shorthand path like `pdfcraft:///F:/foo/bar.pdf#page=3`
    let raw_path = match file_value {
        Some(f) => f,
        None => {
            if authority_trimmed.eq_ignore_ascii_case("open") || authority_trimmed.is_empty() {
                return Err("链接中缺少 file 参数".into());
            }
            percent_decode(authority_and_path)?
        }
    };

    let normalized = normalize_windows_path(&raw_path);
    if normalized.is_empty() {
        return Err("链接中的文件路径为空".into());
    }

    Ok(DeepLinkTarget {
        path: PathBuf::from(normalized),
        page,
        nameddest,
    })
}

fn normalize_windows_path(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    // Strip optional `file:///` or `file://` prefix inside decoded `file=` parameter
    if let Some(rest) = s.strip_prefix("file:///").or_else(|| s.strip_prefix("FILE:///")) {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("file://").or_else(|| s.strip_prefix("FILE://")) {
        // UNC path like `file://server/share/doc.pdf` -> `\\server\share\doc.pdf`
        s = format!("\\\\{}", rest.replace('/', "\\"));
    }

    // Strip leading `/` before a Windows drive letter, e.g. `/F:/foo/bar.pdf` -> `F:/foo/bar.pdf`
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        s = s[1..].to_string();
    }

    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        s = s.replace('/', "\\");
    }

    s
}

/// Format CLI argument passed to `pdfcraft.exe`:
/// - `"<path>#nameddest=<dest>"`
/// - `"<path>#page=<N>"`
/// - `"<path>"`
pub fn format_pdfcraft_arg(target: &DeepLinkTarget) -> String {
    let base = target.path.to_string_lossy();
    if let Some(dest) = target.nameddest.as_deref().filter(|d| !d.is_empty()) {
        format!("{base}#nameddest={dest}")
    } else if let Some(page) = target.page.filter(|&p| p >= 1) {
        format!("{base}#page={page}")
    } else {
        base.into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_complex_chinese_path_with_brackets_and_spaces() {
        let p = Path::new(r"C:\Docs\[001]教材\数学\示例文档 必修1 (2024).pdf");
        let uri = build_uri(p, 9);
        assert!(uri.starts_with("pdfcraft://open?file="));
        assert!(uri.ends_with("&page=9"));
        // Must not contain raw brackets, spaces, or backslashes in query value
        assert!(!uri.contains('['));
        assert!(!uri.contains(']'));
        assert!(!uri.contains(' '));

        let parsed = parse_uri(&uri).expect("should parse");
        assert_eq!(parsed.path, p);
        assert_eq!(parsed.page, Some(9));
        assert_eq!(parsed.nameddest, None);
        assert_eq!(
            format_pdfcraft_arg(&parsed),
            r"C:\Docs\[001]教材\数学\示例文档 必修1 (2024).pdf#page=9"
        );
    }

    #[test]
    fn roundtrip_parentheses_hash_and_plus_in_filename() {
        let p = Path::new(r"C:\Docs\【示例清单】C# + Math (2024版) (1).pdf");
        let uri = build_uri(p, 15);
        assert!(!uri.contains('('));
        assert!(!uri.contains(')'));
        assert!(!uri.contains('#'));
        assert!(!uri.contains('+'));

        let parsed = parse_uri(&uri).expect("should parse");
        assert_eq!(parsed.path, p);
        assert_eq!(parsed.page, Some(15));
    }

    #[test]
    fn markdown_link_escapes_brackets_in_stem() {
        let p = Path::new(r"F:\[03]数 2019版人教A版.pdf");
        let md = build_markdown_link(p, 42);
        assert!(md.starts_with(r"[\[03\]数 2019版人教A版 P.42](pdfcraft://open?file="));
        assert!(md.ends_with("&page=42)"));
    }

    #[test]
    fn shorthand_and_file_prefix_parsing() {
        let parsed = parse_uri("pdfcraft:///F:/docs/a%20b.pdf#page=7").expect("shorthand");
        assert_eq!(parsed.path, PathBuf::from(r"F:\docs\a b.pdf"));
        assert_eq!(parsed.page, Some(7));

        let parsed2 = parse_uri("PDFCRAFT://open/?path=file%3A%2F%2F%2FC%3A%2Ftest.pdf&page=0").expect("zero page ignored");
        assert_eq!(parsed2.path, PathBuf::from(r"C:\test.pdf"));
        assert_eq!(parsed2.page, None);

        let parsed3 = parse_uri("pdfcraft://open?file=C%3A%2Fmanual.pdf&nameddest=Intro%201").expect("nameddest");
        assert_eq!(parsed3.path, PathBuf::from(r"C:\manual.pdf"));
        assert_eq!(parsed3.nameddest.as_deref(), Some("Intro 1"));
        assert_eq!(format_pdfcraft_arg(&parsed3), r"C:\manual.pdf#nameddest=Intro 1");
    }

    #[test]
    fn rejects_invalid_uris() {
        assert!(parse_uri("").is_err());
        assert!(parse_uri("https://example.com").is_err());
        assert!(parse_uri("pdfcraft://open?page=3").is_err());
        assert!(parse_uri("pdfcraft://open?file=%ZZ").is_err());
    }
}
