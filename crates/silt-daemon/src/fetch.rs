//! Clean SSRF-safe HTTP(S) fetcher and DOI/arXiv verifier for Deep Research
//! (ADR 0164).
//!
//! Sends `Accept: text/markdown, text/html;q=0.9`, blocks private/loopback/
//! metadata addresses, caps body size and timeout, converts HTML to clean
//! Markdown, and records paywalls or bot challenges honestly without bypassing
//! them.
//!
//! Every connection, redirects' included, resolves through [`PublicOnly`], so
//! the addresses checked are the ones connected to: a name that rebinds to a
//! private address between a check and the connection can't get through.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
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
        // "This network" 0.0.0.0/8
        || octets[0] == 0
        // CGNAT 100.64.0.0/10
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        // IETF protocol assignments 192.0.0.0/24, documentation 192.0.2.0/24
        || (octets[0] == 192 && octets[1] == 0 && (octets[2] == 0 || octets[2] == 2))
        // Benchmarking 198.18.0.0/15
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        || octets[0] >= 240
}

fn is_forbidden_v6(ip: Ipv6Addr, allow_loopback: bool) -> bool {
    if allow_loopback && ip.is_loopback() {
        return false;
    }
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    let segs = ip.segments();
    // IPv4-mapped, IPv4-compatible and NAT64 (64:ff9b::/96) addresses reach the IPv4 they embed.
    let embedded = |hi: u16, lo: u16| Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
    if let Some(v4) = ip.to_ipv4() {
        return is_forbidden_v4(v4, allow_loopback);
    }
    if segs[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_forbidden_v4(embedded(segs[6], segs[7]), allow_loopback);
    }
    // 6to4 2002::/16 carries its IPv4 in the next 32 bits.
    if segs[0] == 0x2002 {
        return is_forbidden_v4(embedded(segs[1], segs[2]), allow_loopback);
    }
    ip.is_multicast()
        // Unique local fc00::/7
        || (segs[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10, and the deprecated site-local fec0::/10
        || (segs[0] & 0xffc0) == 0xfe80
        || (segs[0] & 0xffc0) == 0xfec0
        // Discard-only 100::/64
        || segs[..4] == [0x100, 0, 0, 0]
        // Documentation 2001:db8::/32
        || (segs[0] == 0x2001 && segs[1] == 0xdb8)
}

pub(crate) fn is_forbidden_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4, allow_loopback),
        IpAddr::V6(v6) => is_forbidden_v6(v6, allow_loopback),
    }
}

/// Validates a URL is `http://` or `https://`, carries no credentials, and does
/// not name a loopback, private, link-local, or `.local`/`.internal` host.
pub(crate) fn validate_url(raw: &str, allow_loopback: bool) -> Result<(reqwest::Url, String), String> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|error| format!("invalid URL: {error}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("only http:// and https:// URLs can be fetched, not {}://", url.scheme()));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URLs with embedded credentials aren't fetched".into());
    }
    let host = url.host_str().ok_or_else(|| "URL has no host".to_owned())?.to_ascii_lowercase();
    let host = host.trim_end_matches('.').to_owned();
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
    Ok((url, host))
}

/// Resolves names to their public addresses only, refusing a name with any
/// private, loopback or metadata address among them.
struct PublicOnly {
    allow_loopback: bool,
}

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allow_loopback = self.allow_loopback;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = public_addrs(&host, allow_loopback).await?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

async fn public_addrs(host: &str, allow_loopback: bool) -> Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, 0)).await?.collect();
    if addrs.is_empty() {
        return Err(format!("{host} has no address").into());
    }
    if addrs.iter().any(|addr| is_forbidden_ip(addr.ip(), allow_loopback)) {
        return Err(format!("{host} resolves to a private, loopback or metadata address").into());
    }
    Ok(addrs)
}

/// Fetches a public URL cleanly, returning normalized Markdown and honest
/// reachability status (`Ok`, `Paywalled`, `Blocked`, or `Broken`).
pub(crate) async fn fetch_url(raw: &str, offline: bool) -> FetchResult {
    fetch_url_with(raw, offline, false).await
}

pub(crate) async fn fetch_url_with(raw: &str, offline: bool, allow_loopback: bool) -> FetchResult {
    fetch_checked(raw, offline, allow_loopback, allow_loopback).await
}

/// `literal_loopback` lets a URL name a loopback address itself, and
/// `named_loopback` lets a name resolve to one; tests tell them apart.
async fn fetch_checked(raw: &str, offline: bool, literal_loopback: bool, named_loopback: bool) -> FetchResult {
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

    let (parsed, host) = match validate_url(&url_str, literal_loopback) {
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

    // A name whose addresses aren't all public is refused here with a clear
    // reason; the client's resolver holds every connection to the same rule.
    if host.trim_matches(['[', ']']).parse::<IpAddr>().is_err()
        && let Err(error) = public_addrs(&host, named_loopback).await
    {
        let blocked = error.to_string().contains("resolves to");
        return FetchResult {
            url: url_str,
            final_url: None,
            domain,
            title: String::new(),
            status: if blocked { SourceStatus::Blocked } else { SourceStatus::Broken },
            http_status: None,
            markdown: String::new(),
            excerpt: String::new(),
            reason: Some(if blocked { error.to_string() } else { format!("DNS lookup failed: {error}") }),
        };
    }

    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        if let Err(why) = validate_url(attempt.url().as_str(), literal_loopback) {
            return attempt.error(why);
        }
        attempt.follow()
    });

    // No proxy: one would resolve and connect for us, past the resolver's check.
    let client = match reqwest::Client::builder()
        .timeout(FETCH_TIMEOUT)
        .redirect(redirect_policy)
        .user_agent(USER_AGENT)
        .no_proxy()
        .dns_resolver(Arc::new(PublicOnly { allow_loopback: named_loopback }))
        .build()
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
        assert!(validate_url("http://localhost./", false).is_err(), "a trailing dot names the same host");
        assert!(validate_url("http://2130706433/", false).is_err(), "a numeric host is 127.0.0.1");
    }

    #[test]
    fn ipv6_forms_of_private_ipv4_are_blocked() {
        for blocked in [
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::10.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "2002:c0a8:0101::1",
            "fec0::1",
            "fd00::1",
            "fe80::1",
            "2001:db8::1",
            "0.1.2.3",
            "192.0.0.8",
        ] {
            assert!(is_forbidden_ip(blocked.parse().unwrap(), false), "{blocked} should be blocked");
        }
        for public in ["2606:4700:4700::1111", "64:ff9b::808:808", "1.1.1.1"] {
            assert!(!is_forbidden_ip(public.parse().unwrap(), false), "{public} is public");
        }
    }

    #[tokio::test]
    async fn names_that_resolve_to_loopback_are_refused_even_after_a_redirect() {
        assert!(public_addrs("localhost", false).await.is_err());
        let app = Router::new().route("/md", get(|| async { ([("content-type", "text/markdown")], "# Secret") })).route(
            "/hop",
            get(|axum::extract::State(port): axum::extract::State<u16>| async move {
                axum::response::Redirect::temporary(&format!("http://localhost:{port}/md"))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app.with_state(port)).await;
        });

        let direct = fetch_checked(&format!("http://127.0.0.1:{port}/md"), false, true, false).await;
        assert_eq!(direct.status, SourceStatus::Ok, "the literal address is allowed here: {:?}", direct.reason);
        let redirected = fetch_checked(&format!("http://127.0.0.1:{port}/hop"), false, true, false).await;
        assert_eq!(redirected.status, SourceStatus::Broken, "{redirected:?}");
        assert!(!redirected.markdown.contains("Secret"));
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
