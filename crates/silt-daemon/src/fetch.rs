//! Clean SSRF-safe HTTP(S) fetcher and DOI/arXiv verifier for Deep Research
//! (ADR 0164).
//!
//! Sends `Accept: text/markdown, text/html;q=0.9`, blocks private/loopback/
//! metadata addresses, caps body size and timeout, converts HTML to clean
//! Markdown, and records paywalls or bot challenges honestly without bypassing
//! them.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use futures_util::StreamExt as _;
use silt_research::{SourceStatus, extract_arxiv_id, extract_doi, extract_domain, html_to_clean_markdown, make_excerpt};

const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const DOI_TIMEOUT: Duration = Duration::from_secs(6);
const MAX_FETCH_BYTES: usize = 4 * 1024 * 1024;
const USER_AGENT: &str = "SiltResearch/0.1 (+https://silt.dev)";

#[derive(Debug, Clone)]
pub(crate) struct FetchResult {
    pub(crate) url: String,
    pub(crate) final_url: Option<String>,
    pub(crate) domain: String,
    pub(crate) title: String,
    pub(crate) status: SourceStatus,
    pub(crate) http_status: Option<u16>,
    pub(crate) markdown: String,
    pub(crate) excerpt: String,
    pub(crate) reason: Option<String>,
}

fn is_forbidden_v4(ip: Ipv4Addr, allow_loopback: bool) -> bool {
    if allow_loopback && ip.is_loopback() {
        return false;
    }
    let octets = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        // CGNAT 100.64.0.0/10
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        // Documentation / benchmarking
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        || octets[0] >= 240
}

fn is_forbidden_v6(ip: Ipv6Addr, allow_loopback: bool) -> bool {
    if allow_loopback && ip.is_loopback() {
        return false;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_forbidden_v4(v4, allow_loopback);
    }
    let segs = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique local fc00::/7
        || (segs[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (segs[0] & 0xffc0) == 0xfe80
}

pub(crate) fn is_forbidden_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4, allow_loopback),
        IpAddr::V6(v6) => is_forbidden_v6(v6, allow_loopback),
    }
}

/// Validates a URL is `http://` or `https://`, carries no credentials, and does
/// not name a loopback, private, link-local, or `.local`/`.internal` host.
pub(crate) fn validate_url(raw: &str, allow_loopback: bool) -> Result<(reqwest::Url, String, u16), String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|error| format!("invalid URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("only http:// and https:// URLs can be fetched, not {}://", url.scheme()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with embedded credentials aren't fetched".into());
    }
    let host = url.host_str().ok_or_else(|| "URL has no host".to_owned())?.to_ascii_lowercase();
    let port = url.port_or_known_default().unwrap_or(443);
    if !allow_loopback
        && (host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host.ends_with(".internal"))
    {
        return Err(format!("host {host} is local/internal and blocked from research fetches"));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
        && is_forbidden_ip(ip, allow_loopback)
    {
        return Err(format!("address {ip} is private or loopback and blocked from research fetches"));
    }
    Ok((url, host, port))
}

fn allow_loopback_env() -> bool {
    std::env::var("SILT_RESEARCH_ALLOW_LOOPBACK").is_ok_and(|value| matches!(value.trim(), "1" | "true"))
}

/// Fetches a public URL cleanly, returning normalized Markdown and honest
/// reachability status (`Ok`, `Paywalled`, `Blocked`, or `Broken`).
pub(crate) async fn fetch_url(raw: &str, offline: bool) -> FetchResult {
    fetch_url_with(raw, offline, allow_loopback_env()).await
}

pub(crate) async fn fetch_url_with(raw: &str, offline: bool, allow_loopback: bool) -> FetchResult {
    let url_str = raw.trim().to_owned();
    let domain = extract_domain(&url_str);
    if offline {
        return FetchResult {
            url: url_str,
            final_url: None,
            domain,
            title: String::new(),
            status: SourceStatus::Blocked,
            http_status: None,
            markdown: String::new(),
            excerpt: String::new(),
            reason: Some("this machine is offline".into()),
        };
    }

    let (parsed, host, port) = match validate_url(&url_str, allow_loopback) {
        Ok(ok) => ok,
        Err(why) => {
            return FetchResult {
                url: url_str,
                final_url: None,
                domain,
                title: String::new(),
                status: SourceStatus::Blocked,
                http_status: None,
                markdown: String::new(),
                excerpt: String::new(),
                reason: Some(why),
            };
        }
    };

    // Resolve DNS upfront so private/metadata IPs behind public hostnames are blocked.
    let resolved = match tokio::net::lookup_host((host.as_str(), port)).await {
        Ok(addrs) => addrs.collect::<Vec<_>>(),
        Err(error) => {
            return FetchResult {
                url: url_str,
                final_url: None,
                domain,
                title: String::new(),
                status: SourceStatus::Broken,
                http_status: None,
                markdown: String::new(),
                excerpt: String::new(),
                reason: Some(format!("DNS lookup failed: {error}")),
            };
        }
    };
    if resolved.is_empty() || resolved.iter().any(|addr| is_forbidden_ip(addr.ip(), allow_loopback)) {
        return FetchResult {
            url: url_str,
            final_url: None,
            domain,
            title: String::new(),
            status: SourceStatus::Blocked,
            http_status: None,
            markdown: String::new(),
            excerpt: String::new(),
            reason: Some("host resolved to a private, loopback, or metadata IP address".into()),
        };
    }

    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        if let Err(why) = validate_url(attempt.url().as_str(), allow_loopback) {
            return attempt.error(why);
        }
        attempt.follow()
    });

    let client = match reqwest::Client::builder().timeout(FETCH_TIMEOUT).redirect(redirect_policy).user_agent(USER_AGENT).build()
    {
        Ok(client) => client,
        Err(error) => {
            return FetchResult {
                url: url_str,
                final_url: None,
                domain,
                title: String::new(),
                status: SourceStatus::Broken,
                http_status: None,
                markdown: String::new(),
                excerpt: String::new(),
                reason: Some(format!("HTTP client error: {error}")),
            };
        }
    };

    let response =
        match client.get(parsed).header(reqwest::header::ACCEPT, "text/markdown, text/html;q=0.9, text/plain;q=0.8").send().await
        {
            Ok(response) => response,
            Err(error) => {
                return FetchResult {
                    url: url_str,
                    final_url: None,
                    domain,
                    title: String::new(),
                    status: SourceStatus::Broken,
                    http_status: None,
                    markdown: String::new(),
                    excerpt: String::new(),
                    reason: Some(format!("network error: {error}")),
                };
            }
        };

    let final_url_str = response.url().as_str().to_owned();
    let final_domain = extract_domain(&final_url_str);
    let final_url = (final_url_str != url_str).then_some(final_url_str);
    let code = response.status().as_u16();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|val| val.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    match code {
        402 => {
            return FetchResult {
                url: url_str,
                final_url,
                domain: final_domain,
                title: String::new(),
                status: SourceStatus::Paywalled,
                http_status: Some(code),
                markdown: String::new(),
                excerpt: String::new(),
                reason: Some("HTTP 402 Payment Required".into()),
            };
        }
        401 | 403 | 429 => {
            return FetchResult {
                url: url_str,
                final_url,
                domain: final_domain,
                title: String::new(),
                status: SourceStatus::Blocked,
                http_status: Some(code),
                markdown: String::new(),
                excerpt: String::new(),
                reason: Some(format!("HTTP {code} access restricted or rate-limited; not bypassed")),
            };
        }
        400..=599 => {
            return FetchResult {
                url: url_str,
                final_url,
                domain: final_domain,
                title: String::new(),
                status: SourceStatus::Broken,
                http_status: Some(code),
                markdown: String::new(),
                excerpt: String::new(),
                reason: Some(format!("HTTP {code}")),
            };
        }
        _ => {}
    }

    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(chunk) => {
                let remaining = MAX_FETCH_BYTES.saturating_sub(bytes.len());
                if remaining == 0 {
                    break;
                }
                bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
            }
            Err(error) => {
                return FetchResult {
                    url: url_str,
                    final_url,
                    domain: final_domain,
                    title: String::new(),
                    status: SourceStatus::Broken,
                    http_status: Some(code),
                    markdown: String::new(),
                    excerpt: String::new(),
                    reason: Some(format!("read error: {error}")),
                };
            }
        }
    }

    let is_markdown = content_type.contains("text/markdown") || content_type.contains("text/x-markdown");
    let is_plain = content_type.contains("text/plain") || content_type.contains("application/json");
    let is_html = content_type.contains("text/html") || content_type.contains("application/xhtml") || content_type.is_empty();

    if is_markdown || is_plain {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let title = first_markdown_heading(&text).unwrap_or_else(|| final_domain.clone());
        let excerpt = make_excerpt(&text, 320);
        FetchResult {
            url: url_str,
            final_url,
            domain: final_domain,
            title,
            status: SourceStatus::Ok,
            http_status: Some(code),
            markdown: text,
            excerpt,
            reason: None,
        }
    } else if is_html {
        let html = String::from_utf8_lossy(&bytes);
        let extracted = html_to_clean_markdown(&html);
        let title = if extracted.title.is_empty() { final_domain.clone() } else { extracted.title };
        FetchResult {
            url: url_str,
            final_url,
            domain: final_domain,
            title,
            status: extracted.status_hint,
            http_status: Some(code),
            markdown: extracted.markdown,
            excerpt: extracted.excerpt,
            reason: extracted.reason,
        }
    } else {
        FetchResult {
            url: url_str,
            final_url,
            domain: final_domain.clone(),
            title: final_domain,
            status: SourceStatus::Ok,
            http_status: Some(code),
            markdown: String::new(),
            excerpt: format!("Non-text resource ({content_type}, {} bytes)", bytes.len()),
            reason: Some(format!("binary content ({content_type}) not extracted")),
        }
    }
}

fn first_markdown_heading(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_prefix("# ").map(|rest| rest.trim().to_owned()))
        .filter(|h| !h.is_empty())
}

/// Verifies a DOI via CrossRef or an arXiv ID via arXiv's metadata API when online.
/// Returns `None` if offline or the URL carries no DOI/arXiv identifier.
pub(crate) async fn verify_doi_or_arxiv(url: &str, offline: bool) -> Option<bool> {
    if offline {
        return None;
    }
    let endpoint = if let Some(doi) = extract_doi(url) {
        format!("https://api.crossref.org/works/{doi}")
    } else {
        let arxiv = extract_arxiv_id(url)?;
        format!("https://export.arxiv.org/api/query?id_list={arxiv}")
    };
    let client = reqwest::Client::builder().timeout(DOI_TIMEOUT).user_agent(USER_AGENT).build().ok()?;
    let resp = client.get(&endpoint).send().await.ok()?;
    Some(resp.status().is_success())
}

#[cfg(test)]
mod tests {
    use axum::{Router, http::StatusCode, routing::get};

    use super::*;

    #[test]
    fn ssrf_blocks_private_loopback_and_metadata_urls() {
        for blocked in [
            "http://127.0.0.1:8080/secret",
            "http://localhost/admin",
            "http://169.254.169.254/latest/meta-data/",
            "http://10.0.0.1/internal",
            "http://192.168.1.1/",
            "http://[::1]/",
            "http://service.local/",
            "file:///etc/passwd",
            "https://user:pass@example.com/",
        ] {
            assert!(validate_url(blocked, false).is_err(), "{blocked} should be blocked");
        }
        assert!(validate_url("https://example.com/article", false).is_ok());
    }

    #[tokio::test]
    async fn fetch_handles_markdown_html_403_and_offline() {
        let app = Router::new()
            .route("/md", get(|| async { ([("content-type", "text/markdown")], "# Clean Doc\n\nBody text.") }))
            .route(
                "/html",
                get(|| async {
                    (
                        [("content-type", "text/html; charset=utf-8")],
                        "<html><head><title>Article</title></head><body><script>bad()</script><h1>Title</h1><p>Hello world.</p></body></html>",
                    )
                }),
            )
            .route("/blocked", get(|| async { (StatusCode::FORBIDDEN, "Bot blocked") }))
            .route("/paywall", get(|| async { (StatusCode::PAYMENT_REQUIRED, "Pay up") }));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let md = fetch_url_with(&format!("http://127.0.0.1:{port}/md"), false, true).await;
        assert_eq!(md.status, SourceStatus::Ok);
        assert_eq!(md.title, "Clean Doc");
        assert!(md.markdown.contains("Body text."));

        let html = fetch_url_with(&format!("http://127.0.0.1:{port}/html"), false, true).await;
        assert_eq!(html.status, SourceStatus::Ok);
        assert_eq!(html.title, "Article");
        assert!(html.markdown.contains("# Title"));
        assert!(!html.markdown.contains("bad()"));

        let blocked = fetch_url_with(&format!("http://127.0.0.1:{port}/blocked"), false, true).await;
        assert_eq!(blocked.status, SourceStatus::Blocked);
        assert_eq!(blocked.http_status, Some(403));

        let paywall = fetch_url_with(&format!("http://127.0.0.1:{port}/paywall"), false, true).await;
        assert_eq!(paywall.status, SourceStatus::Paywalled);
        assert_eq!(paywall.http_status, Some(402));

        let offline = fetch_url_with(&format!("http://127.0.0.1:{port}/md"), true, true).await;
        assert_eq!(offline.status, SourceStatus::Blocked);
        assert!(offline.reason.as_deref().unwrap_or("").contains("offline"));
    }
}
