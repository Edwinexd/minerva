//! GET a URL a user typed, for content on the public web only.
//!
//! The fetch runs inside the cluster, so a URL naming an internal address
//! would reach services that trust their network (SSRF). Each hop's host is
//! resolved here, every address must be public, and the connection is
//! pinned to those addresses so a second DNS answer cannot swap in a
//! private one. Redirects are followed by hand to check each hop the same
//! way.
//!
//! Public addresses are not all public services: the node's own address
//! answers on ports the firewall hides from outside (the k3s API, kubelet,
//! the NodePorts behind Apache). So only the standard web ports are
//! fetched, and the service refuses Minerva's own host
//! (`MINERVA_WEBFETCH_REFUSE_HOSTS`). The pod's NetworkPolicy enforces
//! the same from outside the process.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

const MAX_REDIRECTS: usize = 5;
const TIMEOUT: Duration = Duration::from_secs(20);

/// What the server sent.
#[derive(Debug)]
pub struct Fetched {
    /// The URL the body came from, after redirects.
    pub url: reqwest::Url,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// Why a fetch failed. `Blocked` and `Invalid` are the caller's input;
/// the others are the remote side.
#[derive(Debug, PartialEq)]
pub enum FetchError {
    Invalid,
    Blocked,
    Unreachable(String),
    Status(u16),
    TooLarge,
}

/// Parse a user-typed URL: http(s), a host, no credentials, on port 80 or
/// 443.
pub fn parse(input: &str) -> Result<reqwest::Url, FetchError> {
    let url = reqwest::Url::parse(input.trim()).map_err(|_| FetchError::Invalid)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(FetchError::Invalid);
    }
    if !matches!(url.port_or_known_default(), Some(80 | 443)) {
        return Err(FetchError::Blocked);
    }
    Ok(url)
}

/// GET `url`, following up to [`MAX_REDIRECTS`] redirects, with the body
/// capped at `max_bytes`. A hop resolving to any of `refuse` (the caller's
/// own host) is blocked like a private address.
pub async fn get(
    url: reqwest::Url,
    max_bytes: usize,
    user_agent: &str,
    accept: &str,
    refuse: &[IpAddr],
) -> Result<Fetched, FetchError> {
    let mut url = url;
    for _ in 0..=MAX_REDIRECTS {
        let addrs = resolve_public(&url, refuse).await?;
        let host = url.host_str().ok_or(FetchError::Invalid)?.to_string();
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .resolve_to_addrs(&host, &addrs)
            .no_proxy()
            .build()
            .map_err(|e| FetchError::Unreachable(e.to_string()))?;
        let mut resp = client
            .get(url.clone())
            .header(reqwest::header::USER_AGENT, user_agent)
            .header(reqwest::header::ACCEPT, accept)
            .send()
            .await
            .map_err(|e| FetchError::Unreachable(e.to_string()))?;
        let status = resp.status();
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|l| l.to_str().ok())
                .ok_or(FetchError::Status(status.as_u16()))?;
            let next = url.join(location).map_err(|_| FetchError::Invalid)?;
            url = parse(next.as_str())?;
            continue;
        }
        if !status.is_success() {
            return Err(FetchError::Status(status.as_u16()));
        }
        if resp
            .content_length()
            .is_some_and(|n| n as usize > max_bytes)
        {
            return Err(FetchError::TooLarge);
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let mut bytes = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| FetchError::Unreachable(e.to_string()))?
        {
            if bytes.len() + chunk.len() > max_bytes {
                return Err(FetchError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(Fetched {
            url,
            content_type,
            bytes,
        });
    }
    Err(FetchError::Unreachable("too many redirects".into()))
}

/// The host's addresses, all of which must be public and none in `refuse`.
async fn resolve_public(
    url: &reqwest::Url,
    refuse: &[IpAddr],
) -> Result<Vec<SocketAddr>, FetchError> {
    let port = url.port_or_known_default().ok_or(FetchError::Invalid)?;
    let addrs = resolve(url.host_str().ok_or(FetchError::Invalid)?, port)
        .await
        .map_err(FetchError::Unreachable)?;
    if addrs.is_empty() {
        return Err(FetchError::Unreachable("no address".into()));
    }
    if addrs
        .iter()
        .any(|a| !is_public(a.ip()) || refuse.contains(&a.ip()))
    {
        return Err(FetchError::Blocked);
    }
    Ok(addrs)
}

/// A URL host's addresses: an IP literal as is, a name through DNS.
async fn resolve(host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
    let literal = host.trim_start_matches('[').trim_end_matches(']');
    match literal.parse::<IpAddr>() {
        Ok(ip) => Ok(vec![SocketAddr::new(ip, port)]),
        Err(_) => tokio::net::lookup_host((host, port))
            .await
            .map(|a| a.collect())
            .map_err(|e| e.to_string()),
    }
}

/// The addresses of `hosts` (names or IP literals), for `get`'s
/// `refuse`. A name that does not resolve adds nothing.
pub async fn addresses_of(hosts: &[String]) -> Vec<IpAddr> {
    let mut out = Vec::new();
    for host in hosts {
        if let Ok(addrs) = resolve(host, 443).await {
            out.extend(addrs.into_iter().map(|a| a.ip()));
        }
    }
    out
}

/// Globally routable unicast. Everything private, shared, loopback,
/// link-local, documentation, benchmarking or reserved is refused; for
/// IPv6 only global unicast (2000::/3) is allowed at all, which also rules
/// out the IPv4-compatible, site-local, NAT64 and discard ranges.
pub fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_v4(v4);
            }
            let s = v6.segments();
            (s[0] & 0xe000) == 0x2000 // global unicast
                && !((s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                    || s[0] == 0x2002 // 6to4
                    || (s[0] == 0x2001 && s[1] < 0x0200)) // IETF protocol assignments
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b)) // shared (CGNAT)
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 192 && b == 168)
        || (a == 198 && (18..20).contains(&b)) // benchmarking
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_addresses_are_refused() {
        for ip in [
            "127.0.0.1",
            "10.42.0.7",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "255.255.255.255",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:10.0.0.1",
            "64:ff9b::a00:1",
            "64:ff9b:1::1",
            "::7f00:1",
            "fec0::1",
            "100::1",
            "2001:db8::1",
            "2002:a00:1::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["130.237.0.1", "8.8.8.8", "2001:6b0::1"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn only_plain_http_urls_parse() {
        assert!(parse("https://www.uu.se/utbildning/kursplan?query=45443").is_ok());
        assert!(parse(" http://example.org/a.pdf ").is_ok());
        assert_eq!(parse("file:///etc/passwd"), Err(FetchError::Invalid));
        assert_eq!(
            parse("https://user:pw@example.org/"),
            Err(FetchError::Invalid)
        );
        assert_eq!(parse("kursplan.pdf"), Err(FetchError::Invalid));
        // Only the web ports: the node's own address answers on others.
        assert!(parse("https://example.org:443/a").is_ok());
        assert_eq!(
            parse("https://minerva.dsv.su.se:6443/"),
            Err(FetchError::Blocked)
        );
        assert_eq!(
            parse("http://minerva.dsv.su.se:30090/api"),
            Err(FetchError::Blocked)
        );
    }

    #[tokio::test]
    async fn a_loopback_host_is_blocked_before_connecting() {
        let url = parse("http://127.0.0.1/x").unwrap();
        assert_eq!(
            get(url, 1024, "test", "*/*", &[]).await.unwrap_err(),
            FetchError::Blocked
        );
        let url = parse("http://localhost/x").unwrap();
        assert_eq!(
            get(url, 1024, "test", "*/*", &[]).await.unwrap_err(),
            FetchError::Blocked
        );
    }

    #[tokio::test]
    async fn the_callers_own_address_is_refused() {
        let url = parse("http://8.8.8.8/x").unwrap();
        let own = ["8.8.8.8".parse().unwrap()];
        assert_eq!(
            get(url, 1024, "test", "*/*", &own).await.unwrap_err(),
            FetchError::Blocked
        );
        assert_eq!(
            addresses_of(&["127.0.0.1".into(), "[::1]".into()]).await,
            vec![
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                "::1".parse::<IpAddr>().unwrap()
            ]
        );
        assert!(addresses_of(&["no-such-host.invalid".into()])
            .await
            .is_empty());
    }
}
