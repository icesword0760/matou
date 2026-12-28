//! Unified resolution and routing for Markdown links rendered in conversation cards.
//!
//! AI responses frequently emit bare absolute paths (`/Users/.../中文.html`),
//! relative project paths (`docs/report.md#L10-L20`), `file://` URIs, or web URLs.
//! Passing raw local paths or unencoded non-ASCII strings straight to macOS
//! `NSURL initWithString:` causes LaunchServices/Finder `-50` (`paramErr`) dialogs.
//! This module classifies every target before dispatch so previewable files open
//! directly in the right-side Files drawer, HTML/media/external files open safely
//! via the OS file opener, web URLs route through Matou's link router, and missing
//! paths surface a gentle in-app notice instead of a system error alert.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedMarkdownLink {
    /// `http://`, `https://`, or `mailto:` URL (non-ASCII and spaces percent-encoded).
    WebUrl(String),
    /// Existing local file or directory to open directly in the right-side Files drawer.
    DrawerFile {
        root: PathBuf,
        relative: PathBuf,
        line: Option<usize>,
    },
    /// Existing local file that should be opened with the OS default application
    /// (e.g. `.html`, `.pdf`, `.mp4`, office documents, archives).
    SystemPath(PathBuf),
    /// Local path that does not currently exist on disk.
    MissingPath(PathBuf),
    /// Blocked or unsupported link scheme (e.g. `javascript:`, `data:`).
    Unsupported(String),
}

/// Percent-encode whitespace and non-ASCII bytes in an `http(s)` / `mailto` URL
/// while preserving already-valid ASCII URI structure and existing `%XX` escapes.
pub fn encode_web_url(url: &str) -> String {
    let trimmed = url.trim();
    let mut out = String::with_capacity(trimmed.len());
    for byte in trimmed.as_bytes() {
        let b = *byte;
        let safe = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.' | b'_' | b'~' | b':' | b'/' | b'?' | b'#' | b'[' | b']' | b'@'
                    | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';'
                    | b'=' | b'%'
            );
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn resolve_markdown_link(raw_target: &str, card_cwd: Option<&Path>) -> ResolvedMarkdownLink {
    let trimmed = strip_angle_brackets(raw_target.trim());
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return ResolvedMarkdownLink::Unsupported(trimmed.to_owned());
    }

    if let Some(scheme) = extract_url_scheme(trimmed) {
        let lower = scheme.to_ascii_lowercase();
        match lower.as_str() {
            "http" | "https" | "mailto" => {
                return ResolvedMarkdownLink::WebUrl(encode_web_url(trimmed));
            }
            "file" => {
                return resolve_file_uri(trimmed, card_cwd);
            }
            _ => {
                return ResolvedMarkdownLink::Unsupported(trimmed.to_owned());
            }
        }
    }

    let (candidate_raw, line) = split_path_and_line(trimmed);
    let Some(path) = expand_local_path(candidate_raw, card_cwd) else {
        return ResolvedMarkdownLink::Unsupported(trimmed.to_owned());
    };
    classify_local_path(path, line, card_cwd)
}

fn strip_angle_brackets(s: &str) -> &str {
    s.strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .map(str::trim)
        .unwrap_or(s)
}

/// Extracts a URI scheme (`[A-Za-z][A-Za-z0-9+.-]*:`) while ensuring a single-letter
/// Windows drive prefix like `C:\foo` or `D:/bar` is NOT misclassified as a scheme.
fn extract_url_scheme(s: &str) -> Option<&str> {
    let colon = s.find(':')?;
    if colon == 0 {
        return None;
    }
    if colon == 1 {
        let bytes = s.as_bytes();
        if bytes[0].is_ascii_alphabetic()
            && matches!(bytes.get(2), Some(b'\\' | b'/'))
        {
            return None;
        }
    }
    let scheme = &s[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    // Only treat as a URL scheme if followed by `://` or known opaque schemes (`mailto:`, `javascript:`, `data:`, `vbscript:`).
    let rest = &s[colon + 1..];
    let lower = scheme.to_ascii_lowercase();
    if rest.starts_with("//")
        || matches!(
            lower.as_str(),
            "mailto" | "javascript" | "data" | "vbscript" | "about" | "tel"
        )
    {
        Some(scheme)
    } else {
        None
    }
}

fn resolve_file_uri(uri: &str, card_cwd: Option<&Path>) -> ResolvedMarkdownLink {
    let Some(rest) = uri
        .strip_prefix("file://")
        .or_else(|| uri.strip_prefix("FILE://"))
    else {
        return ResolvedMarkdownLink::Unsupported(uri.to_owned());
    };
    let (before_frag, frag) = match rest.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (rest, None),
    };
    let before_query = before_frag.split_once('?').map_or(before_frag, |(p, _)| p);
    let without_host = before_query
        .strip_prefix("localhost")
        .or_else(|| before_query.strip_prefix("LOCALHOST"))
        .unwrap_or(before_query);

    let decoded = percent_decode_utf8(without_host);
    // Normalize Windows `/D:/path` -> `D:/path`.
    let normalized = if decoded.len() >= 3
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        &decoded[1..]
    } else {
        decoded.as_str()
    };

    let line = frag.and_then(parse_line_fragment);
    let path = PathBuf::from(normalized);
    classify_local_path(path, line, card_cwd)
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_line_fragment(frag: &str) -> Option<usize> {
    let f = frag.trim();
    let rest = f
        .strip_prefix('L')
        .or_else(|| f.strip_prefix('l'))
        .unwrap_or(f);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n = digits.parse::<usize>().ok()?;
    (n > 0).then_some(n)
}

/// Splits optional `#L10`, `#L10-L20`, `:10`, or `:10:5` line suffix from a local path,
/// never touching a Windows drive prefix (`C:\...`).
fn split_path_and_line(raw: &str) -> (&str, Option<usize>) {
    if let Some((path, frag)) = raw.split_once('#') {
        if let Some(line) = parse_line_fragment(frag) {
            return (path, Some(line));
        }
        return (path, None);
    }

    // Check trailing `:line` or `:line:col` when the exact path doesn't exist verbatim.
    if !Path::new(raw).exists() {
        if let Some((prefix, last)) = raw.rsplit_once(':') {
            if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
                // Handle `:line:col`
                if let Some((prefix2, mid)) = prefix.rsplit_once(':') {
                    if !mid.is_empty()
                        && mid.bytes().all(|b| b.is_ascii_digit())
                        && prefix2.len() > 1
                    {
                        if let Ok(line) = mid.parse::<usize>() {
                            if line > 0 {
                                return (prefix2, Some(line));
                            }
                        }
                    }
                }
                // Handle `:line` (preserve single-char Windows drive `C:`)
                if prefix.len() > 1 {
                    if let Ok(line) = last.parse::<usize>() {
                        if line > 0 {
                            return (prefix, Some(line));
                        }
                    }
                }
            }
        }
    }
    (raw, None)
}

fn expand_local_path(raw: &str, card_cwd: Option<&Path>) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let decoded = if raw.contains('%') && !Path::new(raw).exists() {
        percent_decode_utf8(raw)
    } else {
        raw.to_owned()
    };
    if let Some(rest) = decoded.strip_prefix("~/").or_else(|| decoded.strip_prefix("~\\")) {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
        return Some(PathBuf::from(home).join(rest));
    }
    let p = PathBuf::from(&decoded);
    if p.is_absolute() || looks_like_windows_absolute(&decoded) {
        Some(p)
    } else {
        card_cwd.map(|cwd| cwd.join(p))
    }
}

fn looks_like_windows_absolute(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

fn should_open_with_system(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "html"
            | "htm"
            | "xhtml"
            | "pdf"
            | "mp4"
            | "mov"
            | "m4v"
            | "webm"
            | "mkv"
            | "avi"
            | "mp3"
            | "wav"
            | "m4a"
            | "flac"
            | "ogg"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "key"
            | "pages"
            | "numbers"
            | "zip"
            | "tar"
            | "gz"
            | "tgz"
            | "7z"
            | "rar"
            | "dmg"
            | "pkg"
            | "app"
            | "exe"
            | "msi"
    )
}

fn classify_local_path(
    path: PathBuf,
    line: Option<usize>,
    card_cwd: Option<&Path>,
) -> ResolvedMarkdownLink {
    if !path.exists() {
        return ResolvedMarkdownLink::MissingPath(path);
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
    if canonical.is_dir() {
        return ResolvedMarkdownLink::DrawerFile {
            root: canonical,
            relative: PathBuf::new(),
            line: None,
        };
    }
    if should_open_with_system(&canonical) {
        return ResolvedMarkdownLink::SystemPath(canonical);
    }

    // Prefer workspace-relative breadcrumbs when the target lives inside the card's cwd.
    if let Some(cwd) = card_cwd.and_then(|d| d.canonicalize().ok()) {
        if let Ok(rel) = canonical.strip_prefix(&cwd) {
            if !rel.as_os_str().is_empty() {
                return ResolvedMarkdownLink::DrawerFile {
                    root: cwd,
                    relative: rel.to_path_buf(),
                    line,
                };
            }
        }
    }

    // Otherwise open in the right-side drawer rooted at the file's parent directory.
    if let (Some(parent), Some(name)) = (canonical.parent(), canonical.file_name()) {
        return ResolvedMarkdownLink::DrawerFile {
            root: parent.to_path_buf(),
            relative: PathBuf::from(name),
            line,
        };
    }

    ResolvedMarkdownLink::SystemPath(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn encodes_chinese_web_urls_without_breaking_ascii_structure() {
        let resolved = resolve_markdown_link(
            "https://zh.wikipedia.org/wiki/码头?q=测试 1#段落",
            None,
        );
        assert_eq!(
            resolved,
            ResolvedMarkdownLink::WebUrl(
                "https://zh.wikipedia.org/wiki/%E7%A0%81%E5%A4%B4?q=%E6%B5%8B%E8%AF%95%201#%E6%AE%B5%E8%90%BD"
                    .into()
            )
        );
    }

    #[test]
    fn resolves_chinese_html_to_system_path_and_chinese_md_to_drawer() {
        let dir = TempDir::new().unwrap();
        let review_dir = dir.path().join("四端复验-1216-2000").join("独立审查复验");
        std::fs::create_dir_all(&review_dir).unwrap();
        let html = review_dir.join("四端补测.html");
        let md = review_dir.join("反重力复审.md");
        std::fs::write(&html, "<html><body>ok</body></html>").unwrap();
        std::fs::write(&md, "# 复审报告\n").unwrap();

        let html_link = format!("<{}>", html.display());
        assert_eq!(
            resolve_markdown_link(&html_link, None),
            ResolvedMarkdownLink::SystemPath(html.canonicalize().unwrap())
        );

        let md_link = format!("<{}>", md.display());
        assert_eq!(
            resolve_markdown_link(&md_link, None),
            ResolvedMarkdownLink::DrawerFile {
                root: review_dir.canonicalize().unwrap(),
                relative: PathBuf::from("反重力复审.md"),
                line: None,
            }
        );
    }

    #[test]
    fn resolves_project_relative_code_link_with_line_range_inside_cwd() {
        let dir = TempDir::new().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        let file = src.join("engine.rs");
        std::fs::write(&file, "fn main() {}\n").unwrap();

        assert_eq!(
            resolve_markdown_link("src/engine.rs#L12-L20", Some(dir.path())),
            ResolvedMarkdownLink::DrawerFile {
                root: dir.path().canonicalize().unwrap(),
                relative: PathBuf::from("src/engine.rs"),
                line: Some(12),
            }
        );
        assert_eq!(
            resolve_markdown_link("src/engine.rs:42:7", Some(dir.path())),
            ResolvedMarkdownLink::DrawerFile {
                root: dir.path().canonicalize().unwrap(),
                relative: PathBuf::from("src/engine.rs"),
                line: Some(42),
            }
        );
    }

    #[test]
    fn resolves_percent_encoded_file_uri_with_line_fragment() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("中文报告.md");
        std::fs::write(&file, "hello").unwrap();
        let canonical = file.canonicalize().unwrap();
        let encoded_uri = format!(
            "file://{}/%E4%B8%AD%E6%96%87%E6%8A%A5%E5%91%8A.md#L7",
            dir.path().canonicalize().unwrap().display()
        );
        assert_eq!(
            resolve_markdown_link(&encoded_uri, Some(dir.path())),
            ResolvedMarkdownLink::DrawerFile {
                root: dir.path().canonicalize().unwrap(),
                relative: PathBuf::from("中文报告.md"),
                line: Some(7),
            }
        );
        assert!(canonical.exists());
    }

    #[test]
    fn missing_local_path_returns_missing_not_system_open() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("不存在的文件.html");
        assert_eq!(
            resolve_markdown_link(&missing.display().to_string(), Some(dir.path())),
            ResolvedMarkdownLink::MissingPath(missing)
        );
    }

    #[test]
    fn rejects_javascript_and_data_schemes() {
        assert!(matches!(
            resolve_markdown_link("javascript:alert(1)", None),
            ResolvedMarkdownLink::Unsupported(_)
        ));
        assert!(matches!(
            resolve_markdown_link("data:text/html,<h1>x</h1>", None),
            ResolvedMarkdownLink::Unsupported(_)
        ));
    }
}
