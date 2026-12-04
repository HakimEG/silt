//! Pure HTML-to-Markdown readability extractor, URL/DOI/arXiv parsers, and
//! JSON payload extraction from agent responses (ADR 0164).

use crate::model::SourceStatus;

/// Result of extracting clean readable Markdown from an HTML document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedPage {
    pub title: String,
    pub markdown: String,
    pub excerpt: String,
    pub status_hint: SourceStatus,
    pub reason: Option<String>,
}

/// Extracts the bare host/domain from an HTTP(S) or custom URL.
pub fn extract_domain(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let host_port = without_scheme.split(['/', '?', '#']).next().unwrap_or(without_scheme);
    let host = host_port.split('@').next_back().unwrap_or(host_port);
    let bare = host.split(':').next().unwrap_or(host).trim_start_matches("www.");
    if bare.is_empty() { trimmed.to_owned() } else { bare.to_ascii_lowercase() }
}

/// Extracts a DOI (`10.xxxx/...`) from a URL or text if present.
pub fn extract_doi(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for start in 0..bytes.len() {
        if text[start..].starts_with("10.") {
            let after = &text[start + 3..];
            let digits = after.bytes().take_while(u8::is_ascii_digit).count();
            if digits >= 4 && after.as_bytes().get(digits) == Some(&b'/') {
                let rest = &after[digits + 1..];
                let suffix_len = rest
                    .bytes()
                    .take_while(|b| !b.is_ascii_whitespace() && !matches!(b, b'"' | b'\'' | b'<' | b'>' | b')' | b']'))
                    .count();
                if suffix_len > 0 {
                    let candidate = text[start..start + 3 + digits + 1 + suffix_len].trim_end_matches(['.', ',', ';']);
                    return Some(candidate.to_owned());
                }
            }
        }
    }
    None
}

/// Extracts an arXiv identifier (e.g. `2506.12594` or `2506.12594v2`) if present.
pub fn extract_arxiv_id(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    for needle in ["arxiv.org/abs/", "arxiv.org/pdf/", "arxiv:"] {
        if let Some(pos) = lower.find(needle) {
            let rest = &text[pos + needle.len()..];
            let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '/')).collect();
            let id = id.trim_end_matches(".pdf").trim_end_matches(['.', ',', ';']);
            if id.len() >= 9 && id.contains('.') {
                return Some(id.to_owned());
            }
        }
    }
    None
}

/// Extracts the outermost JSON object from an agent's final response:
/// prefers a fenced ```json ... ``` block, otherwise scans for the largest
/// balanced `{ ... }` span.
pub fn extract_json_block(text: &str) -> Option<&str> {
    if let Some(start_fence) = text.find("```json") {
        let after = &text[start_fence + 7..];
        let body = after.strip_prefix('\r').unwrap_or(after);
        let body = body.strip_prefix('\n').unwrap_or(body);
        if let Some(end_fence) = body.find("```") {
            let slice = body[..end_fence].trim();
            if slice.starts_with('{') && slice.ends_with('}') {
                return Some(slice);
            }
        }
    }
    let bytes = text.as_bytes();
    let mut best: Option<&str> = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            let mut depth = 0usize;
            let mut in_str = false;
            let mut escape = false;
            let mut j = i;
            while j < bytes.len() {
                let b = bytes[j];
                if in_str {
                    if escape {
                        escape = false;
                    } else if b == b'\\' {
                        escape = true;
                    } else if b == b'"' {
                        in_str = false;
                    }
                } else {
                    match b {
                        b'"' => in_str = true,
                        b'{' => depth += 1,
                        b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                let candidate = &text[i..=j];
                                if best.is_none_or(|prev| candidate.len() > prev.len()) {
                                    best = Some(candidate);
                                }
                                i = j;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                j += 1;
            }
        }
        i += 1;
    }
    best
}

/// Converts raw HTML into clean Markdown while stripping boilerplate tags
/// (`script`, `style`, `noscript`, `svg`, `nav`, `footer`, `aside`) and
/// detecting CAPTCHA/bot-wall/paywall challenge pages honestly.
pub fn html_to_clean_markdown(html: &str) -> ExtractedPage {
    let title = extract_html_title(html).unwrap_or_default();
    let lower = html.to_ascii_lowercase();

    // Honest challenge/paywall detection (never bypasses CAPTCHAs or bot-walls).
    let blocked_markers = [
        "cf-challenge",
        "challenges.cloudflare.com",
        "just a moment...",
        "verify you are human",
        "enable javascript and cookies to continue",
        "g-recaptcha",
        "hcaptcha",
        "turnstile",
        "attention required! | cloudflare",
    ];
    if blocked_markers.iter().any(|m| lower.contains(m)) && html.len() < 80_000 {
        return ExtractedPage {
            title: if title.is_empty() { "Blocked challenge page".into() } else { title },
            markdown: String::new(),
            excerpt: String::new(),
            status_hint: SourceStatus::Blocked,
            reason: Some("bot-wall or human-verification challenge encountered; not bypassed".into()),
        };
    }

    let stripped = strip_ignored_blocks(html);
    let markdown = tags_to_markdown(&stripped);
    let markdown = collapse_blank_lines(&markdown);

    let paywall_markers =
        ["subscribe to continue reading", "sign in to read the full article", "this article is for subscribers"];
    let md_lower = markdown.to_ascii_lowercase();
    let (status_hint, reason) = if paywall_markers.iter().any(|m| md_lower.contains(m)) && markdown.len() < 1_800 {
        (SourceStatus::Paywalled, Some("publisher paywall detected; only preview text available".into()))
    } else {
        (SourceStatus::Ok, None)
    };

    let excerpt = make_excerpt(&markdown, 320);
    ExtractedPage { title, markdown, excerpt, status_hint, reason }
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open_end = lower[start..].find('>')? + start + 1;
    let close = lower[open_end..].find("</title>")? + open_end;
    let decoded = decode_entities(&html[open_end..close]);
    let clean: String = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() { None } else { Some(clean) }
}

fn strip_ignored_blocks(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    let skip_tags = ["script", "style", "noscript", "template", "nav", "footer", "aside", "iframe"];
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comments
            if lower[i..].starts_with("<!--") {
                if let Some(end) = lower[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
                break;
            }
            let mut skipped = false;
            for tag in skip_tags {
                let open = format!("<{tag}");
                if lower[i..].starts_with(&open)
                    && lower.as_bytes().get(i + open.len()).is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
                {
                    let close = format!("</{tag}>");
                    if let Some(end) = lower[i..].find(&close) {
                        i += end + close.len();
                    } else {
                        i = bytes.len();
                    }
                    skipped = true;
                    break;
                }
            }
            if skipped {
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn tags_to_markdown(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let chars: Vec<char> = html.chars().collect();
    let mut i = 0;
    let mut in_pre = false;
    while i < chars.len() {
        if chars[i] == '<' {
            let start = i;
            while i < chars.len() && chars[i] != '>' {
                i += 1;
            }
            let tag_raw: String = chars[start + 1..i.min(chars.len())].iter().collect();
            if i < chars.len() {
                i += 1;
            }
            let tag_trim = tag_raw.trim();
            let closing = tag_trim.starts_with('/');
            let name: String = tag_trim
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            match (name.as_str(), closing) {
                ("h1", false) => out.push_str("\n\n# "),
                ("h2", false) => out.push_str("\n\n## "),
                ("h3", false) => out.push_str("\n\n### "),
                ("h4" | "h5" | "h6", false) => out.push_str("\n\n#### "),
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "div" | "section" | "article" | "tr", true) => {
                    out.push_str("\n\n");
                }
                ("br", _) => out.push('\n'),
                ("li", false) => out.push_str("\n- "),
                ("td" | "th", true) => out.push_str(" | "),
                ("pre", false) => {
                    in_pre = true;
                    out.push_str("\n\n```\n");
                }
                ("pre", true) => {
                    in_pre = false;
                    out.push_str("\n```\n\n");
                }
                ("code", false) if !in_pre => out.push('`'),
                ("code", true) if !in_pre => out.push('`'),
                ("blockquote", false) => out.push_str("\n\n> "),
                _ => {}
            }
        } else {
            let start = i;
            while i < chars.len() && chars[i] != '<' {
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            let decoded = decode_entities(&text);
            if in_pre {
                out.push_str(&decoded);
            } else {
                let mut prev_ws = out.ends_with([' ', '\n', '\t']);
                for ch in decoded.chars() {
                    if ch.is_whitespace() {
                        if !prev_ws {
                            out.push(' ');
                            prev_ws = true;
                        }
                    } else {
                        out.push(ch);
                        prev_ws = false;
                    }
                }
            }
        }
    }
    out
}

fn decode_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&mdash;", "—")
        .replace("&ndash;", "–")
        .replace("&hellip;", "…")
}

fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blanks = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            blanks += 1;
            if blanks <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blanks = 0;
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out.trim().to_owned()
}

pub fn make_excerpt(text: &str, max_chars: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = flat.chars().take(max_chars).collect();
    if flat.chars().count() > max_chars {
        out.push('…');
    }
    out
}
