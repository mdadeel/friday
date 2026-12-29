use crate::error::{Result, SearchError};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

/// Maximum number of redirects followed by [`SafeWebFetcher::fetch_raw`].
const MAX_REDIRECTS: usize = 5;

pub struct SafeWebFetcher {
    client: reqwest::Client,
    max_body_bytes: usize,
}

impl Default for SafeWebFetcher {
    fn default() -> Self {
        Self::new(5 * 1024 * 1024) // 5 MB limit per Arena specs §3.4
    }
}

impl SafeWebFetcher {
    pub fn new(max_body_bytes: usize) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            // Redirects are followed manually in `fetch_raw` so every hop is
            // re-validated against the SSRF policy.
            .redirect(reqwest::redirect::Policy::none())
            // Every hostname is resolved through the SSRF guard, which refuses
            // private addresses at connect time (this also defeats DNS
            // rebinding between our own check and the connection).
            .dns_resolver(Arc::new(SsrfGuardResolver))
            .build()
            .unwrap_or_default();

        Self {
            client,
            max_body_bytes,
        }
    }

    /// Validates the target URL to ensure safe external retrieval and block SSRF attacks.
    ///
    /// This checks the scheme, blocked hostnames and literal IP addresses. Hostnames
    /// are additionally resolved and checked by [`SafeWebFetcher::fetch_raw`].
    pub fn validate_url(&self, raw_url: &str) -> Result<Url> {
        let parsed = Url::parse(raw_url).map_err(|e| SearchError::InvalidUrl(e.to_string()))?;
        validate_parsed_url(&parsed)?;
        Ok(parsed)
    }

    /// Fetches the raw HTML content of the target URL safely.
    pub async fn fetch_raw(&self, raw_url: &str) -> Result<(String, u16)> {
        let mut url = self.validate_url(raw_url)?;
        let mut redirects = 0;

        let response = loop {
            ensure_host_resolves_publicly(&url).await?;

            let response = self
                .client
                .get(url.as_str())
                .header(
                    "User-Agent",
                    "EDITH-Research-Bot/2.0 (+https://github.com/mdadeel/friday)",
                )
                .header(
                    "Accept",
                    "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.8",
                )
                .send()
                .await
                .map_err(|e| SearchError::Network(format!("HTTP request failed: {e}")))?;

            if !response.status().is_redirection() {
                break response;
            }
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                break response;
            };
            if redirects >= MAX_REDIRECTS {
                return Err(SearchError::Network(format!(
                    "Too many redirects (more than {MAX_REDIRECTS})"
                )));
            }
            redirects += 1;
            url = next_redirect_url(&url, location)?;
        };

        let status = response.status().as_u16();

        // Check Content-Length header if present
        if let Some(len) = response.content_length() {
            if len as usize > self.max_body_bytes {
                return Err(SearchError::ContentTooLarge {
                    size: len as usize,
                    limit: self.max_body_bytes,
                });
            }
        }

        let body_bytes = response
            .bytes()
            .await
            .map_err(|e| SearchError::Network(format!("Failed to read response body: {e}")))?;

        if body_bytes.len() > self.max_body_bytes {
            return Err(SearchError::ContentTooLarge {
                size: body_bytes.len(),
                limit: self.max_body_bytes,
            });
        }

        let body_str = String::from_utf8_lossy(&body_bytes).to_string();
        Ok((body_str, status))
    }
}

/// Checks scheme, blocked hostnames and literal IP hosts of an already parsed URL.
fn validate_parsed_url(parsed: &Url) -> Result<()> {
    // 1. Only http and https permitted
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(SearchError::InvalidUrl(format!(
            "Unsupported scheme '{}': only http and https are allowed",
            parsed.scheme()
        )));
    }

    // 2. Prohibit loopback / private IP / localhost targets
    match parsed.host() {
        Some(url::Host::Domain(domain)) => {
            let domain_lower = domain.to_lowercase();
            let domain_lower = domain_lower.trim_end_matches('.');
            if domain_lower == "localhost"
                || domain_lower.ends_with(".localhost")
                || domain_lower.ends_with(".local")
                || domain_lower.ends_with(".internal")
            {
                return Err(SearchError::SsrfBlocked(format!(
                    "Domain '{domain}' is prohibited by SSRF policy"
                )));
            }
        }
        Some(url::Host::Ipv4(ipv4)) => {
            if is_blocked_ip(IpAddr::V4(ipv4)) {
                return Err(SearchError::SsrfBlocked(format!(
                    "IPv4 address '{ipv4}' is in a private/local range"
                )));
            }
        }
        Some(url::Host::Ipv6(ipv6)) => {
            if is_blocked_ip(IpAddr::V6(ipv6)) {
                return Err(SearchError::SsrfBlocked(format!(
                    "IPv6 address '{ipv6}' is in a private/local range"
                )));
            }
        }
        None => {
            return Err(SearchError::InvalidUrl("Missing host in URL".to_string()));
        }
    }

    Ok(())
}

/// Resolves a redirect `Location` against the current URL and validates the target.
fn next_redirect_url(current: &Url, location: &str) -> Result<Url> {
    let next = current
        .join(location)
        .map_err(|e| SearchError::InvalidUrl(format!("Invalid redirect target: {e}")))?;
    validate_parsed_url(&next)?;
    Ok(next)
}

/// Resolves the URL's hostname and rejects it if any address is private or local.
///
/// This runs before each request so the error is reported clearly even when an
/// HTTP proxy (which resolves names itself) is configured.
async fn ensure_host_resolves_publicly(url: &Url) -> Result<()> {
    let Some(url::Host::Domain(domain)) = url.host() else {
        // Literal IPs were already checked by `validate_parsed_url`.
        return Ok(());
    };
    let port = url.port_or_known_default().unwrap_or(80);
    resolve_public(domain, port).await.map(|_| ())
}

/// Resolves `host` and returns its addresses, or an error if resolution fails,
/// returns nothing, or yields any private/local address.
async fn resolve_public(host: &str, port: u16) -> Result<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| SearchError::Network(format!("Failed to resolve '{host}': {e}")))?
        .collect();
    if addrs.is_empty() {
        return Err(SearchError::Network(format!(
            "'{host}' did not resolve to any address"
        )));
    }
    if let Some(blocked) = addrs.iter().find(|a| is_blocked_ip(a.ip())) {
        return Err(SearchError::SsrfBlocked(format!(
            "Host '{host}' resolves to private/local address '{}'",
            blocked.ip()
        )));
    }
    Ok(addrs)
}

/// DNS resolver used by the fetch client: it refuses names that resolve to a
/// private or local address, so the connection only ever goes to vetted IPs.
struct SsrfGuardResolver;

impl reqwest::dns::Resolve for SsrfGuardResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = resolve_public(&host, 0).await?;
            let addrs: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

/// Returns true for addresses that a web fetch must never reach: loopback,
/// private, link-local, CGNAT, multicast, reserved and similar ranges, including
/// IPv4 addresses embedded in IPv6 (mapped, compatible and NAT64 forms).
fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(ipv4: Ipv4Addr) -> bool {
    let [a, b, c, _] = ipv4.octets();
    ipv4.is_loopback()
        || ipv4.is_private()
        || ipv4.is_link_local() // includes 169.254.169.254 cloud metadata
        || ipv4.is_broadcast()
        || ipv4.is_documentation()
        || ipv4.is_unspecified()
        || ipv4.is_multicast()
        || a == 0 // 0.0.0.0/8 "this network"
        || (a == 100 && (b & 0xc0) == 64) // 100.64.0.0/10 CGNAT
        || (a == 192 && b == 0 && c == 0) // 192.0.0.0/24 IETF protocol assignments
        || (a == 198 && (b & 0xfe) == 18) // 198.18.0.0/15 benchmarking
        || a >= 240 // 240.0.0.0/4 reserved
}

fn is_blocked_ipv6(ipv6: Ipv6Addr) -> bool {
    // IPv4-mapped (::ffff:a.b.c.d) addresses reach the IPv4 host.
    if let Some(v4) = ipv6.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    let segments = ipv6.segments();
    // IPv4-compatible (::a.b.c.d, deprecated) and NAT64 (64:ff9b::/96) embed IPv4.
    let embedded_v4 = Ipv4Addr::new(
        (segments[6] >> 8) as u8,
        segments[6] as u8,
        (segments[7] >> 8) as u8,
        segments[7] as u8,
    );
    if segments[..6] == [0, 0, 0, 0, 0, 0] && !ipv6.is_loopback() && !ipv6.is_unspecified() {
        return is_blocked_ipv4(embedded_v4);
    }
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_blocked_ipv4(embedded_v4);
    }
    ipv6.is_loopback()
        || ipv6.is_unspecified()
        || ipv6.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00 // Unique local address (fc00::/7)
        || (segments[0] & 0xffc0) == 0xfe80 // Link-local address (fe80::/10)
        || (segments[0] & 0xffc0) == 0xfec0 // Site-local, deprecated (fec0::/10)
        || (segments[0] == 0x2001 && segments[1] == 0x0db8) // Documentation (2001:db8::/32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::dns::Resolve;
    use std::str::FromStr;

    #[test]
    fn test_ssrf_blocking_prohibits_private_ips_and_localhost() {
        let fetcher = SafeWebFetcher::default();

        assert!(fetcher
            .validate_url("http://localhost:8080/secret")
            .is_err());
        assert!(fetcher
            .validate_url("http://127.0.0.1:4242/v1/status")
            .is_err());
        assert!(fetcher.validate_url("http://192.168.1.1/admin").is_err());
        assert!(fetcher.validate_url("http://10.0.0.1/internal").is_err());
        assert!(fetcher.validate_url("http://172.16.0.5/api").is_err());
        assert!(fetcher.validate_url("http://[::1]/root").is_err());
        assert!(fetcher.validate_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn test_valid_urls_pass_validation() {
        let fetcher = SafeWebFetcher::default();

        assert!(fetcher.validate_url("https://www.rust-lang.org").is_ok());
        assert!(fetcher
            .validate_url("https://crates.io/crates/tokio")
            .is_ok());
        assert!(fetcher.validate_url("http://example.com/docs").is_ok());
    }

    #[test]
    fn test_ssrf_blocks_embedded_and_special_ranges() {
        let fetcher = SafeWebFetcher::default();
        for url in [
            "http://[::ffff:127.0.0.1]/",
            "http://[::ffff:7f00:1]/",
            "http://[::ffff:169.254.169.254]/latest/meta-data",
            "http://[::127.0.0.1]/",
            "http://[64:ff9b::a00:1]/",
            "http://[fe80::1]/",
            "http://[fd00::1]/",
            "http://169.254.169.254/latest/meta-data",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://0.1.2.3/",
            "http://224.0.0.1/",
            "http://localhost./",
            "http://LOCALHOST/",
        ] {
            assert!(
                matches!(fetcher.validate_url(url), Err(SearchError::SsrfBlocked(_))),
                "{url} should be blocked"
            );
        }
        // Public addresses, including public IPv4-mapped ones, stay reachable.
        assert!(!is_blocked_ip("93.184.215.14".parse().unwrap()));
        assert!(!is_blocked_ip("::ffff:93.184.215.14".parse().unwrap()));
        assert!(!is_blocked_ip("2606:4700::1111".parse().unwrap()));
        assert!(!is_blocked_ip("100.128.0.1".parse().unwrap()));
    }

    #[test]
    fn test_redirect_targets_are_revalidated() {
        let current = Url::parse("https://example.com/start").unwrap();
        assert!(matches!(
            next_redirect_url(&current, "http://169.254.169.254/latest/meta-data"),
            Err(SearchError::SsrfBlocked(_))
        ));
        assert!(matches!(
            next_redirect_url(&current, "http://[::ffff:10.0.0.1]/"),
            Err(SearchError::SsrfBlocked(_))
        ));
        assert!(next_redirect_url(&current, "file:///etc/passwd").is_err());
        assert_eq!(
            next_redirect_url(&current, "/next?q=1").unwrap().as_str(),
            "https://example.com/next?q=1"
        );
    }

    #[tokio::test]
    async fn test_resolution_to_private_address_is_blocked() {
        // IP literals resolve without network access, so this exercises the
        // resolved-address check deterministically.
        assert!(matches!(
            resolve_public("127.0.0.1", 80).await,
            Err(SearchError::SsrfBlocked(_))
        ));
        assert!(matches!(
            resolve_public("::ffff:192.168.0.1", 80).await,
            Err(SearchError::SsrfBlocked(_))
        ));
        assert!(resolve_public("93.184.215.14", 80).await.is_ok());
    }

    #[tokio::test]
    async fn test_guard_resolver_refuses_private_addresses() {
        let resolver = SsrfGuardResolver;
        let blocked = resolver
            .resolve(reqwest::dns::Name::from_str("10.1.2.3").unwrap())
            .await;
        assert!(blocked.is_err());
        let allowed = resolver
            .resolve(reqwest::dns::Name::from_str("93.184.215.14").unwrap())
            .await;
        assert!(allowed.is_ok());
    }
}
