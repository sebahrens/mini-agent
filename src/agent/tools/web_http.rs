//! Parent-only bounded HTTP policy shared by native tools and the JS broker.
//! The worker has no client or socket authority. DNS answers are checked before
//! permission approval, and the transport pins exactly those approved addresses.

#[cfg(all(feature = "js", feature = "sandbox"))]
use crate::extras::js::types::EffectServiceError;
use reqwest::Url;
#[cfg(all(feature = "js", feature = "sandbox"))]
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
#[cfg(any(test, all(feature = "js", feature = "sandbox")))]
use std::time::Instant;

pub(crate) const FETCH_MAX_DESTINATION_ADDRESSES: usize = 32;
pub(crate) const FETCH_MAX_REDIRECTS: usize = 5;
pub(crate) const NATIVE_MAX_URL_BYTES: usize = 8192;
pub(crate) const FETCH_DNS_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const FETCH_DNS_MAX_IN_FLIGHT: usize = 4;

pub(crate) fn process_dns_budget() -> Arc<tokio::sync::Semaphore> {
    static BUDGET: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
    BUDGET
        .get_or_init(|| Arc::new(tokio::sync::Semaphore::new(FETCH_DNS_MAX_IN_FLIGHT)))
        .clone()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FetchOrigin {
    pub(crate) scheme: String,
    pub(crate) host: String,
    pub(crate) port: u16,
}

#[derive(Debug, Clone)]
pub(crate) enum FetchOriginPolicy {
    Unrestricted,
    Exact(Vec<FetchOrigin>),
    Deny,
}

#[derive(Debug, Clone)]
pub(crate) struct FetchPolicy {
    pub(crate) origins: FetchOriginPolicy,
    pub(crate) allow_http: bool,
    /// Drop `#fragment`s instead of refusing them (native tools only).
    pub(crate) strip_fragments: bool,
    /// Exact loopback/private origins the user opted into for `web_fetch`
    /// (`web-fetch-local-origins`, user config only). Empty by default.
    pub(crate) local_origins: Vec<LocalOrigin>,
}

/// One `web-fetch-local-origins` entry: scheme, host and a port (`None` is the
/// `:*` wildcard). Admits that origin to loopback/private destinations only;
/// cloud metadata ranges stay denied (see [`validate_local_destinations`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalOrigin {
    scheme: String,
    host: String,
    port: Option<u16>,
}

impl LocalOrigin {
    /// Parses `http://localhost:3000`, `http://127.0.0.1:*` or
    /// `https://intranet.corp`. Paths, queries, credentials and other schemes
    /// are rejected.
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let (raw, wildcard) = match raw.strip_suffix(":*") {
            Some(base) => (base, true),
            None => (raw, false),
        };
        let url = Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || (wildcard && url.port().is_some())
        {
            return None;
        }
        Some(Self {
            scheme: url.scheme().to_owned(),
            host: url.host_str()?.to_ascii_lowercase(),
            port: if wildcard {
                None
            } else {
                Some(url.port_or_known_default()?)
            },
        })
    }

    fn matches(&self, url: &Url) -> bool {
        url.scheme() == self.scheme
            && url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case(&self.host))
            && self
                .port
                .is_none_or(|port| url.port_or_known_default() == Some(port))
    }
}

impl Default for FetchPolicy {
    fn default() -> Self {
        Self {
            origins: FetchOriginPolicy::Unrestricted,
            allow_http: false,
            strip_fragments: false,
            local_origins: Vec::new(),
        }
    }
}

impl FetchPolicy {
    pub(crate) fn from_settings(origins: Option<&[String]>, allow_http: bool) -> Self {
        let Some(origins) = origins else {
            return Self {
                allow_http,
                ..Self::default()
            };
        };
        if origins.is_empty() {
            return Self {
                origins: FetchOriginPolicy::Deny,
                allow_http,
                ..Self::default()
            };
        }
        let parsed = origins
            .iter()
            .map(|origin| parse_configured_origin(origin, allow_http))
            .collect::<Result<Vec<_>, _>>();
        Self {
            origins: parsed
                .map(FetchOriginPolicy::Exact)
                .unwrap_or(FetchOriginPolicy::Deny),
            allow_http,
            ..Self::default()
        }
    }

    /// Adds the user's `web-fetch-local-origins`; unparsable entries are
    /// dropped with a warning rather than widening anything.
    pub(crate) fn with_local_origins(mut self, origins: Option<&[String]>) -> Self {
        self.local_origins = origins
            .unwrap_or_default()
            .iter()
            .filter_map(|raw| {
                let parsed = LocalOrigin::parse(raw);
                if parsed.is_none() {
                    tracing::warn!(
                        "web-fetch-local-origins: ignoring {raw:?}; expected an origin such as http://localhost:3000 or http://127.0.0.1:*"
                    );
                }
                parsed
            })
            .collect();
        self
    }

    /// Whether `url` is one of the listed local origins.
    pub(crate) fn local_origin_matches(&self, url: &Url) -> bool {
        self.local_origins.iter().any(|origin| origin.matches(url))
    }

    pub(crate) fn authorize(&self, raw_url: &str) -> Result<Url, FetchError> {
        let url = normalize_fetch_url_with(raw_url, true, self.strip_fragments)?;
        self.authorize_normalized(url)
    }

    pub(crate) fn authorize_normalized(&self, url: Url) -> Result<Url, FetchError> {
        if url.scheme() == "http" && !self.allow_http && !self.local_origin_matches(&url) {
            return Err(FetchError::SchemeDenied);
        }
        let origin = fetch_origin(&url)?;
        match &self.origins {
            FetchOriginPolicy::Unrestricted => Ok(url),
            FetchOriginPolicy::Exact(origins) if origins.contains(&origin) => Ok(url),
            FetchOriginPolicy::Exact(_) | FetchOriginPolicy::Deny => Err(FetchError::OriginDenied),
        }
    }
}

pub(crate) fn parse_configured_origin(
    raw: &str,
    allow_http: bool,
) -> Result<FetchOrigin, FetchError> {
    let url = normalize_fetch_url(raw, allow_http)?;
    if url.path() != "/" || url.query().is_some() {
        return Err(FetchError::InvalidOrigin);
    }
    fetch_origin(&url)
}

pub(crate) fn normalize_fetch_url(raw: &str, allow_http: bool) -> Result<Url, FetchError> {
    normalize_fetch_url_with(raw, allow_http, false)
}

/// As [`normalize_fetch_url`]; with `strip_fragment` a `#fragment` is dropped
/// instead of refused. The JS broker keeps the strict contract.
pub(crate) fn normalize_fetch_url_with(
    raw: &str,
    allow_http: bool,
    strip_fragment: bool,
) -> Result<Url, FetchError> {
    let mut url = Url::parse(raw).map_err(|_| FetchError::InvalidUrl)?;
    match url.scheme() {
        "https" => {}
        "http" if allow_http => {}
        _ => return Err(FetchError::SchemeDenied),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::EmbeddedCredentials);
    }
    if url.fragment().is_some() {
        if !strip_fragment {
            return Err(FetchError::FragmentDenied);
        }
        // Fragments are never sent to servers (mini-agent-f4610).
        url.set_fragment(None);
    }
    let host = url.host_str().ok_or(FetchError::MissingHost)?;
    if host.is_empty() || host.ends_with('.') {
        return Err(FetchError::InvalidHost);
    }
    let port = url.port_or_known_default().ok_or(FetchError::MissingPort)?;
    if url.port() == Some(port) && matches!((url.scheme(), port), ("https", 443) | ("http", 80)) {
        url.set_port(None).map_err(|_| FetchError::InvalidUrl)?;
    }
    Ok(url)
}

pub(crate) fn fetch_origin(url: &Url) -> Result<FetchOrigin, FetchError> {
    Ok(FetchOrigin {
        scheme: url.scheme().to_string(),
        host: url
            .host_str()
            .ok_or(FetchError::MissingHost)?
            .to_ascii_lowercase(),
        port: url.port_or_known_default().ok_or(FetchError::MissingPort)?,
    })
}

pub(crate) fn validate_public_destinations(addresses: &[SocketAddr]) -> Result<(), FetchError> {
    if addresses.len() > FETCH_MAX_DESTINATION_ADDRESSES {
        Err(FetchError::TooManyDestinations)
    } else if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        Err(FetchError::DestinationDenied)
    } else {
        Ok(())
    }
}

/// Destination check for an origin the user listed in
/// `web-fetch-local-origins`: every address must be public, loopback or
/// private (RFC1918, shared 100.64/10, IPv6 ULA). Link-local and cloud
/// metadata ranges (169.254.0.0/16, Azure WireServer 168.63.129.16),
/// unspecified, multicast and reserved addresses stay denied.
pub(crate) fn validate_local_destinations(addresses: &[SocketAddr]) -> Result<(), FetchError> {
    if addresses.len() > FETCH_MAX_DESTINATION_ADDRESSES {
        Err(FetchError::TooManyDestinations)
    } else if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| !(is_public_ip(address.ip()) || is_local_dev_ip(address.ip())))
    {
        Err(FetchError::DestinationDenied)
    } else {
        Ok(())
    }
}

fn is_local_dev_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => {
            let value = u32::from(address);
            [
                (0x7f00_0000, 8),  // loopback
                (0x0a00_0000, 8),  // RFC1918
                (0xac10_0000, 12), // RFC1918
                (0xc0a8_0000, 16), // RFC1918
                (0x6440_0000, 10), // shared address space (VPN meshes)
            ]
            .into_iter()
            .any(|(network, prefix)| ipv4_in_prefix(value, network, prefix))
        }
        IpAddr::V6(address) => match address.to_ipv4_mapped() {
            Some(mapped) => is_local_dev_ip(IpAddr::V4(mapped)),
            None => address.is_loopback() || ipv6_in_prefix(u128::from(address), 0xfc00 << 112, 7),
        },
    }
}

pub(crate) fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_ipv4(address),
        IpAddr::V6(address) => is_public_ipv6(address),
    }
}

pub(crate) fn is_public_ipv4(address: Ipv4Addr) -> bool {
    let value = u32::from(address);
    ![
        (0x0000_0000, 8),  // current network / unspecified
        (0x0a00_0000, 8),  // RFC1918
        (0x6440_0000, 10), // shared address space
        (0x7f00_0000, 8),  // loopback
        (0xa9fe_0000, 16), // link-local and metadata
        (0xa83f_8110, 32), // Azure WireServer 168.63.129.16 (public-range platform VIP)
        (0xac10_0000, 12), // RFC1918
        (0xc000_0000, 24), // IETF protocol assignments
        (0xc000_0200, 24), // TEST-NET-1
        (0xc058_6300, 24), // deprecated 6to4 relay anycast
        (0xc0a8_0000, 16), // RFC1918
        (0xc612_0000, 15), // benchmarking
        (0xc633_6400, 24), // TEST-NET-2
        (0xcb00_7100, 24), // TEST-NET-3
        (0xe000_0000, 4),  // multicast
        (0xf000_0000, 4),  // reserved and limited broadcast
    ]
    .into_iter()
    .any(|(network, prefix)| ipv4_in_prefix(value, network, prefix))
}

pub(crate) fn ipv4_in_prefix(address: u32, network: u32, prefix: u8) -> bool {
    let mask = u32::MAX.checked_shl(u32::from(32 - prefix)).unwrap_or(0);
    address & mask == network & mask
}

pub(crate) fn is_public_ipv6(address: Ipv6Addr) -> bool {
    if let Some(mapped) = address.to_ipv4_mapped() {
        return is_public_ipv4(mapped);
    }
    let value = u128::from(address);
    if !ipv6_in_prefix(value, 0x2000_u128 << 112, 3) {
        return false;
    }
    ![
        (0x2001_u128 << 112, 23),     // IETF special-use
        (0x2001_0db8_u128 << 96, 32), // documentation
        (0x2002_u128 << 112, 16),     // 6to4 transition addresses
        (0x3fff_u128 << 112, 20),     // documentation
    ]
    .into_iter()
    .any(|(network, prefix)| ipv6_in_prefix(value, network, prefix))
}

pub(crate) fn ipv6_in_prefix(address: u128, network: u128, prefix: u8) -> bool {
    let mask = u128::MAX.checked_shl(u32::from(128 - prefix)).unwrap_or(0);
    address & mask == network & mask
}

pub(crate) const FETCH_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const FETCH_READ_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const FETCH_TOTAL_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(all(feature = "js", feature = "sandbox"))]
pub(crate) const FETCH_CANCELLATION_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);
pub(crate) const FETCH_REQUEST_HEADER_MAX_BYTES: usize = 16 * 1024;
pub(crate) const FETCH_REQUEST_HEADER_MAX_COUNT: usize = 64;
pub(crate) const FETCH_REQUEST_BODY_MAX_BYTES: usize = 256 * 1024;
pub(crate) const FETCH_RESPONSE_HEADER_MAX_BYTES: usize = 64 * 1024;
pub(crate) const FETCH_RESPONSE_HEADER_MAX_COUNT: usize = 128;
pub(crate) const FETCH_RESPONSE_BODY_MAX_BYTES: usize = 1024 * 1024;

// Only the JS broker transport uses these since the native exchange
// returns `NativeFetchResult`.
#[cfg_attr(not(all(feature = "js", feature = "sandbox")), allow(dead_code))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FetchResult {
    pub status: u16,
    pub text: String,
    /// The body was cut at the response limit; `text` holds the first bytes that fit.
    pub truncated: bool,
    /// Invalid bytes were replaced while decoding `text`.
    pub lossy: bool,
    /// Absolute `Location` of a redirect the transport was asked not to follow.
    pub location: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct FetchRequest {
    pub(crate) method: reqwest::Method,
    pub(crate) headers: reqwest::header::HeaderMap,
    pub(crate) body: Option<Vec<u8>>,
    /// Host-chosen `Accept` value (native `web_fetch` only; not a caller
    /// header, so it never blocks redirect following).
    pub(crate) accept: Option<&'static str>,
    /// Connect without an environment proxy (set per hop by the native client
    /// for user-listed local origins).
    pub(crate) direct: bool,
}

impl FetchRequest {
    pub(crate) fn get() -> Self {
        Self {
            method: reqwest::Method::GET,
            headers: reqwest::header::HeaderMap::new(),
            body: None,
            accept: None,
            direct: false,
        }
    }

    pub(crate) fn try_new(
        method: &str,
        headers: &[(String, String)],
        body: Option<String>,
    ) -> Result<Self, FetchError> {
        let method = match method {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            _ => {
                return Err(FetchError::InvalidOptions(
                    "method must be GET or POST".to_string(),
                ));
            }
        };
        if method == reqwest::Method::GET && body.is_some() {
            return Err(FetchError::InvalidOptions(
                "GET requests cannot have a body".to_string(),
            ));
        }
        let mut parsed_headers = reqwest::header::HeaderMap::new();
        for (name, value) in headers {
            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| FetchError::InvalidOptions("invalid header name".to_string()))?;
            if is_forbidden_fetch_header(&name) {
                return Err(FetchError::InvalidOptions(
                    "header is controlled by the host".to_string(),
                ));
            }
            let value = reqwest::header::HeaderValue::from_str(value)
                .map_err(|_| FetchError::InvalidOptions("invalid header value".to_string()))?;
            parsed_headers.append(name, value);
        }
        validate_header_limits(
            &parsed_headers,
            FETCH_REQUEST_HEADER_MAX_COUNT,
            FETCH_REQUEST_HEADER_MAX_BYTES,
            FetchError::RequestHeadersTooLarge,
        )?;
        let body = body.map(String::into_bytes);
        if body
            .as_ref()
            .is_some_and(|body| body.len() > FETCH_REQUEST_BODY_MAX_BYTES)
        {
            return Err(FetchError::RequestBodyTooLarge);
        }
        Ok(Self {
            method,
            headers: parsed_headers,
            body,
            accept: None,
            direct: false,
        })
    }
}

pub(crate) fn is_forbidden_fetch_header(name: &reqwest::header::HeaderName) -> bool {
    let name = name.as_str();
    matches!(
        name,
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "proxy-authorization"
            | "proxy-connection"
            | "authorization"
            | "cookie"
            | "forwarded"
            | "x-forwarded-for"
            | "x-forwarded-host"
            | "x-forwarded-proto"
            | "x-real-ip"
            | "via"
            | "upgrade"
            | "te"
            | "trailer"
            | "accept-encoding"
    ) || name.starts_with("proxy-")
        || name.starts_with("sec-")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FetchError {
    InvalidUrl,
    SchemeDenied,
    EmbeddedCredentials,
    FragmentDenied,
    MissingHost,
    InvalidHost,
    MissingPort,
    InvalidOrigin,
    OriginDenied,
    DnsResolutionFailed,
    DestinationDenied,
    TooManyDestinations,
    #[cfg(all(feature = "js", feature = "sandbox"))]
    Permission(EffectServiceError),
    TooManyRedirects,
    RedirectReplayDenied,
    CrossOriginRedirectDenied,
    #[cfg(all(feature = "js", feature = "sandbox"))]
    UnauditedRedirectDenied,
    InvalidOptions(String),
    ClientBuild(String),
    /// An environment proxy variable (named here, never its value) is set but unusable.
    ProxyUnusable(String),
    Cancelled,
    TimedOut,
    #[cfg(all(feature = "js", feature = "sandbox"))]
    OutcomeUnknown,
    RequestHeadersTooLarge,
    RequestBodyTooLarge,
    RequestFailed(String),
    ResponseHeadersTooLarge,
    ResponseBodyTooLarge,
    UnsupportedContentEncoding,
    InvalidRedirect,
    InvalidUtf8,
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl => formatter.write_str("fetch URL is invalid or ambiguous"),
            Self::SchemeDenied => formatter.write_str("fetch URL scheme is not allowed"),
            Self::FragmentDenied => formatter.write_str("fetch URL fragments are not supported"),
            Self::EmbeddedCredentials => {
                formatter.write_str("fetch URL must not contain embedded credentials")
            }
            Self::MissingHost => formatter.write_str("fetch URL has no host"),
            Self::InvalidHost => formatter.write_str("fetch URL host is invalid or ambiguous"),
            Self::MissingPort => formatter.write_str("fetch URL has no effective port"),
            Self::InvalidOrigin => {
                formatter.write_str("fetch origin configuration must contain only an origin")
            }
            Self::OriginDenied => {
                formatter.write_str("fetch URL origin is not allowed by configuration")
            }
            Self::DnsResolutionFailed => formatter.write_str("fetch DNS resolution failed"),
            Self::DestinationDenied => {
                formatter.write_str("fetch destination is not a public network address")
            }
            Self::TooManyDestinations => {
                formatter.write_str("fetch DNS answer exceeds the destination address limit")
            }
            #[cfg(all(feature = "js", feature = "sandbox"))]
            Self::Permission(error) => write!(formatter, "fetch permission denied: {error}"),
            Self::TooManyRedirects => formatter.write_str("fetch redirect limit exceeded"),
            Self::RedirectReplayDenied => {
                formatter.write_str("fetch refuses to replay a non-GET request after a redirect")
            }
            Self::CrossOriginRedirectDenied => formatter.write_str(
                "fetch refuses to forward caller headers across an origin-changing redirect",
            ),
            #[cfg(all(feature = "js", feature = "sandbox"))]
            Self::UnauditedRedirectDenied => {
                formatter.write_str("fetch redirect requires an independent durable audit record")
            }
            Self::InvalidOptions(message) => write!(formatter, "invalid fetch options: {message}"),
            Self::ClientBuild(message) => write!(formatter, "fetch client setup failed: {message}"),
            Self::ProxyUnusable(variable) => write!(
                formatter,
                "{variable} is set but is not a usable proxy URL (http, https, socks5 or socks5h; socks4 is not supported); refusing a direct connection. Unset it or use http://host:port or socks5h://host:port"
            ),
            Self::Cancelled => formatter.write_str("fetch cancelled"),
            Self::TimedOut => formatter.write_str("fetch timed out"),
            #[cfg(all(feature = "js", feature = "sandbox"))]
            Self::OutcomeUnknown => {
                formatter.write_str("fetch outcome is unknown after request dispatch")
            }
            Self::RequestHeadersTooLarge => {
                formatter.write_str("fetch request headers exceed the configured limit")
            }
            Self::RequestBodyTooLarge => {
                formatter.write_str("fetch request body exceeds the configured limit")
            }
            Self::RequestFailed(message) => write!(formatter, "fetch request failed: {message}"),
            Self::ResponseHeadersTooLarge => {
                formatter.write_str("fetch response headers exceed the configured limit")
            }
            Self::ResponseBodyTooLarge => {
                formatter.write_str("fetch response body exceeds the configured limit")
            }
            Self::UnsupportedContentEncoding => {
                formatter.write_str("fetch response content encoding is not supported")
            }
            Self::InvalidRedirect => formatter.write_str("fetch response has an invalid redirect"),
            Self::InvalidUtf8 => formatter.write_str("fetch response body is not valid UTF-8"),
        }
    }
}

impl std::error::Error for FetchError {}

// Only the JS broker transport uses these since the native exchange
// returns `NativeFetchResult`.
#[cfg_attr(not(all(feature = "js", feature = "sandbox")), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FetchTransportOutcome {
    Complete(FetchResult),
    Redirect(Url),
}

// Only the JS broker transport uses these since the native exchange
// returns `NativeFetchResult`.
#[cfg_attr(not(all(feature = "js", feature = "sandbox")), allow(dead_code))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct FetchLimits {
    pub(crate) connect_timeout: Duration,
    pub(crate) read_timeout: Duration,
    pub(crate) total_timeout: Duration,
    pub(crate) request_header_max_bytes: usize,
    pub(crate) request_header_max_count: usize,
    pub(crate) request_body_max_bytes: usize,
    pub(crate) response_header_max_bytes: usize,
    pub(crate) response_header_max_count: usize,
    pub(crate) response_body_max_bytes: usize,
}

impl Default for FetchLimits {
    fn default() -> Self {
        Self {
            connect_timeout: FETCH_CONNECT_TIMEOUT,
            read_timeout: FETCH_READ_TIMEOUT,
            total_timeout: FETCH_TOTAL_TIMEOUT,
            request_header_max_bytes: FETCH_REQUEST_HEADER_MAX_BYTES,
            request_header_max_count: FETCH_REQUEST_HEADER_MAX_COUNT,
            request_body_max_bytes: FETCH_REQUEST_BODY_MAX_BYTES,
            response_header_max_bytes: FETCH_RESPONSE_HEADER_MAX_BYTES,
            response_header_max_count: FETCH_RESPONSE_HEADER_MAX_COUNT,
            response_body_max_bytes: FETCH_RESPONSE_BODY_MAX_BYTES,
        }
    }
}

/// Small LRU of HTTP clients, each built for exactly one pinned destination
/// set. A client pinned (via `resolve_to_addrs`) for host `h` and addresses `A`
/// is only ever returned for the same `h` and the same address set, so every
/// request still connects only to the answer that was validated and approved
/// for it. A single shared client with a mutable host-to-address map would let
/// two concurrent requests for one host observe each other's answer, so the
/// pin is part of the cache key instead.
pub(crate) struct PinnedClientCache<C> {
    capacity: usize,
    entries: std::sync::Mutex<Vec<(String, Vec<SocketAddr>, C)>>,
}

impl<C: Clone> PinnedClientCache<C> {
    pub(crate) const fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// Synchronous build-or-reuse for callers with no runtime to offload the
    /// build onto (`BLOCKING_CLIENTS`, `js` + `sandbox` only); an async
    /// caller with a runtime should instead use `lookup` and run its build
    /// through `tokio::task::spawn_blocking` before calling `insert`, the
    /// way `send_async` does for `ASYNC_CLIENTS`.
    #[cfg_attr(not(all(feature = "js", feature = "sandbox")), allow(dead_code))]
    pub(crate) fn get_or_build<E>(
        &self,
        key: &str,
        addresses: &[SocketAddr],
        build: impl FnOnce() -> Result<C, E>,
    ) -> Result<C, E> {
        if let Some(client) = self.lookup(key, addresses) {
            return Ok(client);
        }
        // Build the client (TLS/CA setup, possibly hundreds of milliseconds)
        // without holding `entries`: a lock held across that work would
        // serialize every other cache lookup and insert behind it, including
        // unrelated pins and concurrent callers checking only this host.
        let client = build()?;
        Ok(self.insert(key, addresses, client))
    }

    /// Cache lookup only, normalizing `addresses` the same way `insert` does.
    /// A hit moves the entry to most-recently-used.
    pub(crate) fn lookup(&self, key: &str, addresses: &[SocketAddr]) -> Option<C> {
        let pinned = Self::normalize(addresses);
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let index = entries.iter().position(|(entry_key, entry_addresses, _)| {
            entry_key == key && *entry_addresses == pinned
        })?;
        // Most recently used last.
        let entry = entries.remove(index);
        let client = entry.2.clone();
        entries.push(entry);
        Some(client)
    }

    /// Inserts an already-built `client`, reusing a matching entry another
    /// caller raced in and inserted first instead of evicting over it. Call
    /// after building a client a prior `lookup` missed; the build itself
    /// must not run while holding `entries` (see `get_or_build`).
    pub(crate) fn insert(&self, key: &str, addresses: &[SocketAddr], client: C) -> C {
        let pinned = Self::normalize(addresses);
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = entries.iter().position(|(entry_key, entry_addresses, _)| {
            entry_key == key && *entry_addresses == pinned
        }) {
            let entry = entries.remove(index);
            let existing = entry.2.clone();
            entries.push(entry);
            return existing;
        }
        if entries.len() >= self.capacity {
            entries.remove(0);
        }
        entries.push((key.to_owned(), pinned, client.clone()));
        client
    }

    fn normalize(addresses: &[SocketAddr]) -> Vec<SocketAddr> {
        let mut pinned = addresses.to_vec();
        pinned.sort_unstable();
        pinned.dedup();
        pinned
    }
}

#[cfg(all(feature = "js", feature = "sandbox"))]
static BLOCKING_CLIENTS: PinnedClientCache<reqwest::blocking::Client> = PinnedClientCache::new(4);
static ASYNC_CLIENTS: PinnedClientCache<reqwest::Client> = PinnedClientCache::new(16);

#[cfg(all(feature = "js", feature = "sandbox"))]
#[derive(Clone)]
pub(crate) struct FetchTransport {
    client: reqwest::blocking::Client,
    limits: FetchLimits,
    /// Hand a followable 3xx back as an ordinary result (status plus `location`) instead of
    /// asking the caller to authorize the next hop itself.
    return_redirects: bool,
}

#[cfg(all(feature = "js", feature = "sandbox"))]
impl FetchTransport {
    #[cfg(test)]
    pub(crate) fn new(resolved_host: Option<(&str, &[SocketAddr])>) -> Result<Self, FetchError> {
        Self::with_limits(FetchLimits::default(), resolved_host)
    }

    #[cfg(test)]
    pub(crate) fn with_limits(
        limits: FetchLimits,
        resolved_host: Option<(&str, &[SocketAddr])>,
    ) -> Result<Self, FetchError> {
        Self::with_proxy(limits, resolved_host, None)
    }

    /// As [`Self::with_limits`], routing through `proxy` (an environment proxy
    /// URL from `web_proxy`) when given; `None` connects directly.
    pub(crate) fn with_proxy(
        limits: FetchLimits,
        resolved_host: Option<(&str, &[SocketAddr])>,
        proxy: Option<&str>,
    ) -> Result<Self, FetchError> {
        let build = |resolved_host: Option<(&str, &[SocketAddr])>| {
            let mut builder = reqwest::blocking::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_gzip()
                .no_brotli()
                .no_zstd()
                .no_deflate()
                .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
                .pool_idle_timeout(POOL_IDLE_TIMEOUT)
                .connect_timeout(limits.connect_timeout)
                // The blocking client applies this bound to the initial response
                // wait and every subsequent body read. `execute` separately owns
                // the total wall-clock deadline across all successful reads.
                .timeout(limits.read_timeout)
                .user_agent(concat!("mini-agent-js-fetch/", env!("CARGO_PKG_VERSION")));
            builder = match proxy {
                Some(proxy) => builder.proxy(super::web_proxy::proxy_config(proxy)?),
                None => builder.no_proxy(),
            };
            if let Some((host, addresses)) = resolved_host {
                builder = builder.resolve_to_addrs(host, addresses);
            }
            builder
                .build()
                .map_err(|error| FetchError::ClientBuild(error.to_string()))
        };
        // A blocking client owns a runtime thread and TLS context; reuse the
        // one pinned to this exact host and destination set.
        let client = match resolved_host {
            Some((host, addresses)) => {
                let key = format!(
                    "{host}|{}|{}|{}",
                    limits.connect_timeout.as_nanos(),
                    limits.read_timeout.as_nanos(),
                    proxy.unwrap_or("")
                );
                BLOCKING_CLIENTS.get_or_build(&key, addresses, || build(resolved_host))?
            }
            None => build(None)?,
        };
        Ok(Self {
            client,
            limits,
            return_redirects: false,
        })
    }

    /// The script owns the next hop: it re-enters the broker as its own effect, with its own
    /// audit intent, URL screening, destination screening and permission decision.
    pub(crate) fn returning_redirects(mut self, enabled: bool) -> Self {
        self.return_redirects = enabled;
        self
    }

    pub(crate) fn execute(
        &self,
        url: Url,
        request: &FetchRequest,
        is_cancelled: impl Fn() -> bool,
    ) -> Result<FetchTransportOutcome, FetchError> {
        if is_cancelled() {
            return Err(FetchError::Cancelled);
        }
        validate_header_limits(
            &request.headers,
            self.limits.request_header_max_count,
            self.limits.request_header_max_bytes,
            FetchError::RequestHeadersTooLarge,
        )?;
        if request
            .body
            .as_ref()
            .is_some_and(|body| body.len() > self.limits.request_body_max_bytes)
        {
            return Err(FetchError::RequestBodyTooLarge);
        }

        let started = Instant::now();
        let mut builder = self
            .client
            .request(request.method.clone(), url.clone())
            .headers(request.headers.clone());
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        let mut response = builder.send().map_err(map_reqwest_error)?;
        if is_cancelled() {
            return Err(FetchError::Cancelled);
        }
        if started.elapsed() >= self.limits.total_timeout {
            return Err(FetchError::TimedOut);
        }

        validate_header_limits(
            response.headers(),
            self.limits.response_header_max_count,
            self.limits.response_header_max_bytes,
            FetchError::ResponseHeadersTooLarge,
        )?;
        reject_encoded_response(response.headers())?;

        if is_followable_redirect(response.status()) {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or(FetchError::InvalidRedirect)?
                .to_str()
                .map_err(|_| FetchError::InvalidRedirect)?;
            let redirect = url
                .join(location)
                .map_err(|_| FetchError::InvalidRedirect)?;
            if self.return_redirects {
                return Ok(FetchTransportOutcome::Complete(FetchResult {
                    status: response.status().as_u16(),
                    location: Some(redirect.to_string()),
                    ..FetchResult::default()
                }));
            }
            return Ok(FetchTransportOutcome::Redirect(redirect));
        }

        let max = self.limits.response_body_max_bytes;
        let mut truncated = false;
        let mut body = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            if is_cancelled() {
                return Err(FetchError::Cancelled);
            }
            if started.elapsed() >= self.limits.total_timeout {
                return Err(FetchError::TimedOut);
            }
            let read = response.read(&mut buffer).map_err(map_io_error)?;
            if read == 0 {
                break;
            }
            if body.len().saturating_add(read) > max {
                // Keep what fits and say so, as the native `web_fetch` does.
                body.extend_from_slice(&buffer[..max - body.len()]);
                truncated = true;
                break;
            }
            body.extend_from_slice(&buffer[..read]);
        }
        if started.elapsed() >= self.limits.total_timeout {
            return Err(FetchError::TimedOut);
        }
        let (text, lossy) = decode_fetch_body(body, response.headers(), truncated);
        Ok(FetchTransportOutcome::Complete(FetchResult {
            status: response.status().as_u16(),
            text,
            truncated,
            lossy,
            location: None,
        }))
    }
}

/// Text of a retained response body: the declared (or sniffed) charset, else UTF-8. Bytes the
/// decoder cannot represent become U+FFFD and set the returned `lossy` flag; an incomplete
/// multi-byte sequence at a truncation point is dropped without counting as lossy.
#[cfg(all(feature = "js", feature = "sandbox"))]
fn decode_fetch_body(
    mut body: Vec<u8>,
    headers: &reqwest::header::HeaderMap,
    truncated: bool,
) -> (String, bool) {
    let html = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("html"));
    let declared = native_charset(headers);
    let sniffed = if declared.is_none() && html {
        sniff_meta_charset(&body)
    } else {
        None
    };
    let encoding = declared
        .as_deref()
        .or(sniffed.as_deref())
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    if encoding != encoding_rs::UTF_8 {
        let (text, _, had_errors) = encoding.decode(&body);
        return (text.into_owned(), had_errors);
    }
    if truncated
        && let Err(error) = std::str::from_utf8(&body)
        && error.error_len().is_none()
    {
        body.truncate(error.valid_up_to());
    }
    match String::from_utf8(body) {
        Ok(text) => (text, false),
        Err(error) => (String::from_utf8_lossy(error.as_bytes()).into_owned(), true),
    }
}

pub(crate) fn is_followable_redirect(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::MOVED_PERMANENTLY
            | reqwest::StatusCode::FOUND
            | reqwest::StatusCode::SEE_OTHER
            | reqwest::StatusCode::TEMPORARY_REDIRECT
            | reqwest::StatusCode::PERMANENT_REDIRECT
    )
}

pub(crate) fn validate_header_limits(
    headers: &reqwest::header::HeaderMap,
    max_count: usize,
    max_bytes: usize,
    error: FetchError,
) -> Result<(), FetchError> {
    if headers.len() > max_count {
        return Err(error);
    }
    let mut total = 0_usize;
    for (name, value) in headers {
        total = total
            .checked_add(name.as_str().len())
            .and_then(|total| total.checked_add(value.as_bytes().len()))
            .and_then(|total| total.checked_add(4))
            .ok_or_else(|| error.clone())?;
        if total > max_bytes {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(all(feature = "js", feature = "sandbox"))]
pub(crate) fn reject_encoded_response(
    headers: &reqwest::header::HeaderMap,
) -> Result<(), FetchError> {
    for encoding in headers.get_all(reqwest::header::CONTENT_ENCODING) {
        if !encoding
            .to_str()
            .is_ok_and(|encoding| encoding.eq_ignore_ascii_case("identity"))
        {
            return Err(FetchError::UnsupportedContentEncoding);
        }
    }
    Ok(())
}

pub(crate) fn map_reqwest_error(error: reqwest::Error) -> FetchError {
    if error.is_timeout() {
        FetchError::TimedOut
    } else {
        FetchError::RequestFailed(error.to_string())
    }
}

#[cfg(all(feature = "js", feature = "sandbox"))]
pub(crate) fn map_io_error(error: std::io::Error) -> FetchError {
    let mut source = std::error::Error::source(&error);
    let mut timed_out = error.kind() == std::io::ErrorKind::TimedOut
        || error.to_string().to_ascii_lowercase().contains("timed out");
    while let Some(current) = source {
        timed_out |= current
            .downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_timeout)
            || current
                .to_string()
                .to_ascii_lowercase()
                .contains("timed out");
        source = current.source();
    }
    if timed_out {
        FetchError::TimedOut
    } else {
        FetchError::RequestFailed(error.to_string())
    }
}

/// The OS resolver's actual blocking closure owns both the process-wide permit
/// and (for native tools) the current turn's scoped child until it returns.
pub(crate) fn resolve_os_addresses(host: &str, port: u16) -> Result<Vec<SocketAddr>, FetchError> {
    use std::net::ToSocketAddrs;
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|_| FetchError::DnsResolutionFailed)?
        .take(FETCH_MAX_DESTINATION_ADDRESSES + 1)
        .collect::<Vec<_>>();
    if addresses.is_empty() {
        Err(FetchError::DnsResolutionFailed)
    } else {
        Ok(addresses)
    }
}

/// Idle keep-alive connections kept per pinned client. Each client is already
/// keyed by host and validated destination set, so a pooled connection can only
/// reach an address that was validated for that exact cache entry; permission,
/// redirect re-authorization and DNS pinning still run on every call.
const POOL_MAX_IDLE_PER_HOST: usize = 2;
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Per-client bounds for the native (`web_fetch` / `web_search`) exchange.
/// The defaults are the historical strict contract: a body over the cap fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NativeFetchLimits {
    /// Maximum response body bytes retained.
    pub(crate) body_max_bytes: usize,
    /// Keep the first `body_max_bytes` of a larger body and mark the result
    /// truncated instead of failing the exchange.
    pub(crate) truncate_body: bool,
    /// Absolute deadline spanning DNS, approval, every redirect and body read.
    pub(crate) total_timeout: Duration,
    /// Longest idle gap allowed between two body reads.
    pub(crate) read_timeout: Duration,
    /// Bound on establishing the connection (to the destination or, behind an
    /// environment proxy, to the proxy).
    pub(crate) connect_timeout: Duration,
    /// Decode malformed text with replacement characters instead of failing.
    pub(crate) lossy_text: bool,
    /// Do not download a body whose content type is binary (see
    /// `is_textual_content_type`); the result reports the type instead.
    pub(crate) skip_binary_body: bool,
    /// With `skip_binary_body`, still download `application/pdf` bodies (never
    /// truncated into a prefix) and return them in `NativeFetchResult::pdf`.
    pub(crate) accept_pdf: bool,
    /// Retry a GET once after 429/502/503/504 (honoring `Retry-After`) or a
    /// connection failure, inside the same total deadline.
    pub(crate) retry_transient: bool,
    /// Longest the permission prompt may stay open. The network deadline
    /// (`total_timeout`) does not run while the user is deciding; this is the
    /// separate, much longer bound on the human wait itself.
    pub(crate) approval_timeout: Duration,
}

/// Default bound on one permission prompt.
pub(crate) const FETCH_APPROVAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

impl Default for NativeFetchLimits {
    fn default() -> Self {
        Self {
            body_max_bytes: FETCH_RESPONSE_BODY_MAX_BYTES,
            truncate_body: false,
            total_timeout: FETCH_TOTAL_TIMEOUT,
            read_timeout: FETCH_READ_TIMEOUT,
            connect_timeout: FETCH_CONNECT_TIMEOUT,
            lossy_text: false,
            skip_binary_body: false,
            accept_pdf: false,
            retry_transient: false,
            approval_timeout: FETCH_APPROVAL_TIMEOUT,
        }
    }
}

/// Default `web_fetch` total deadline (`web-fetch-timeout-secs`).
pub(crate) const WEB_FETCH_DEFAULT_TIMEOUT_SECS: u64 = 30;
/// Accepted `web-fetch-timeout-secs` range; values outside are clamped.
pub(crate) const WEB_FETCH_TIMEOUT_SECS_RANGE: std::ops::RangeInclusive<u64> = 1..=300;

impl NativeFetchLimits {
    /// Total deadline from a configured second count (clamped to
    /// `WEB_FETCH_TIMEOUT_SECS_RANGE`). The idle read bound derives from it:
    /// half the total, never below the historical three seconds nor above
    /// the total itself.
    pub(crate) fn with_total_timeout_secs(mut self, secs: Option<u64>) -> Self {
        let secs = secs.unwrap_or(WEB_FETCH_DEFAULT_TIMEOUT_SECS).clamp(
            *WEB_FETCH_TIMEOUT_SECS_RANGE.start(),
            *WEB_FETCH_TIMEOUT_SECS_RANGE.end(),
        );
        self.total_timeout = Duration::from_secs(secs);
        self.read_timeout = (self.total_timeout / 2)
            .max(FETCH_READ_TIMEOUT)
            .min(self.total_timeout);
        // The connect bound scales too: a third of the total, never below the
        // historical three seconds nor above the total (mini-agent-788z5).
        self.connect_timeout = (self.total_timeout / 3)
            .max(FETCH_CONNECT_TIMEOUT)
            .min(self.total_timeout);
        self
    }
}

/// Default `web_fetch` raw body cap. HTML shrinks substantially during text
/// conversion, so the cap is larger than the strict shared 1 MiB JS/search cap.
pub(crate) const WEB_FETCH_DEFAULT_BODY_MAX_BYTES: usize = 10 * 1024 * 1024;

/// A completed native exchange. `truncated_at` is set when the body exceeded
/// a truncating cap; `text` then holds only the retained prefix.
/// `content_type` is the sanitized media type essence (`type/subtype`), and
/// `binary` is set when a binary body was skipped (`text` is then empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NativeFetchResult {
    pub status: u16,
    pub text: String,
    pub truncated_at: Option<usize>,
    pub content_type: Option<String>,
    pub binary: bool,
    /// Complete `application/pdf` body, only when `accept_pdf` was set.
    pub pdf: Option<Vec<u8>>,
    /// Parsed delta-seconds `Retry-After`, if the response carried one.
    pub retry_after: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeContentCoding {
    Gzip,
    Deflate,
}

/// Native exchanges advertise only codings they can decode with a bounded
/// output (`gzip`, `deflate`). Any other coding, or a stacked coding list, is
/// refused rather than passed through as garbage text.
fn native_content_coding(
    headers: &reqwest::header::HeaderMap,
) -> Result<Option<NativeContentCoding>, FetchError> {
    let mut coding = None;
    for value in headers.get_all(reqwest::header::CONTENT_ENCODING) {
        let value = value
            .to_str()
            .map_err(|_| FetchError::UnsupportedContentEncoding)?;
        for token in value.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            let next = match token.to_ascii_lowercase().as_str() {
                "identity" => continue,
                "gzip" | "x-gzip" => NativeContentCoding::Gzip,
                "deflate" => NativeContentCoding::Deflate,
                _ => return Err(FetchError::UnsupportedContentEncoding),
            };
            if coding.replace(next).is_some() {
                return Err(FetchError::UnsupportedContentEncoding);
            }
        }
    }
    Ok(coding)
}

/// `type/subtype` essence of a Content-Type header, lowercased and limited to
/// media-type token characters so a hostile header cannot inject text.
fn native_media_type(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let value = headers.get(reqwest::header::CONTENT_TYPE)?.to_str().ok()?;
    let essence = value.split(';').next()?.trim().to_ascii_lowercase();
    (!essence.is_empty()
        && essence.len() <= 127
        && essence.contains('/')
        && essence
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/.+-_".contains(&b)))
    .then_some(essence)
}

fn native_charset(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let value = headers.get(reqwest::header::CONTENT_TYPE)?.to_str().ok()?;
    value.split(';').skip(1).find_map(|param| {
        let (name, value) = param.split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| value.trim().trim_matches(['"', '\'']).to_owned())
    })
}

/// Whether a media type is text that `web_fetch` can usefully convert.
/// A missing type is treated as text (servers commonly omit it).
pub(crate) fn is_textual_content_type(media_type: Option<&str>) -> bool {
    let Some(media_type) = media_type else {
        return true;
    };
    let (kind, subtype) = media_type.split_once('/').unwrap_or((media_type, ""));
    kind == "text"
        || subtype.ends_with("+json")
        || subtype.ends_with("+xml")
        || (kind == "application"
            && matches!(
                subtype,
                "json"
                    | "xml"
                    | "javascript"
                    | "ecmascript"
                    | "x-javascript"
                    | "x-sh"
                    | "x-yaml"
                    | "yaml"
                    | "toml"
                    | "x-toml"
                    | "sql"
                    | "graphql"
                    | "x-ndjson"
                    | "ndjson"
                    | "x-www-form-urlencoded"
            ))
}

/// `<meta charset>` / `http-equiv` sniff over the first KiB of an HTML body
/// when the header names no charset.
fn sniff_meta_charset(body: &[u8]) -> Option<String> {
    let head = String::from_utf8_lossy(&body[..body.len().min(1024)]).to_ascii_lowercase();
    let at = head.find("charset=")? + "charset=".len();
    let rest = head[at..].trim_start_matches(['"', '\'', ' ']);
    let label: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
        .collect();
    (!label.is_empty()).then_some(label)
}

/// Decompress a retained body with an output cap. Output beyond `cap` is a
/// decompression bomb for a strict client and a truncation for a truncating
/// one; either way at most `cap` bytes are ever materialized.
fn native_decode_coding(
    coding: NativeContentCoding,
    body: &[u8],
    cap: usize,
    truncate: bool,
    input_truncated: bool,
) -> Result<(Vec<u8>, bool), FetchError> {
    use std::io::Read as _;
    let mut reader: Box<dyn std::io::Read + '_> = match coding {
        NativeContentCoding::Gzip => Box::new(flate2::read::MultiGzDecoder::new(body)),
        // HTTP "deflate" is zlib-wrapped; some servers send raw DEFLATE.
        NativeContentCoding::Deflate if body.first().is_some_and(|b| b & 0x0f == 8) => {
            Box::new(flate2::read::ZlibDecoder::new(body))
        }
        NativeContentCoding::Deflate => Box::new(flate2::read::DeflateDecoder::new(body)),
    };
    let mut output = Vec::new();
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok((output, input_truncated)),
            Ok(read) => {
                if output.len().saturating_add(read) > cap {
                    if !truncate {
                        return Err(FetchError::ResponseBodyTooLarge);
                    }
                    output.extend_from_slice(&buffer[..cap - output.len()]);
                    return Ok((output, true));
                }
                output.extend_from_slice(&buffer[..read]);
            }
            // A body cut at the compressed cap ends mid-stream; keep what
            // decoded cleanly before that point.
            Err(_) if input_truncated => return Ok((output, true)),
            Err(error) => return Err(FetchError::RequestFailed(error.to_string())),
        }
    }
}

/// Convert a retained body to text using its declared (or sniffed) charset.
/// Strict mode rejects malformed input; lossy mode substitutes U+FFFD.
fn native_decode_text(
    body: Vec<u8>,
    charset: Option<&str>,
    html: bool,
    truncated: bool,
    lossy: bool,
) -> Result<String, FetchError> {
    let sniffed = if charset.is_none() && html {
        sniff_meta_charset(&body)
    } else {
        None
    };
    let label = charset.or(sniffed.as_deref());
    let encoding = label
        .and_then(|label| encoding_rs::Encoding::for_label(label.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    if encoding == encoding_rs::UTF_8 && !lossy {
        return native_body_text(body, truncated);
    }
    if lossy {
        // BOM sniffing overrides the label, as browsers do.
        let (text, _, _) = encoding.decode(&body);
        return Ok(text.into_owned());
    }
    encoding
        .decode_without_bom_handling_and_without_replacement(&body)
        .map(std::borrow::Cow::into_owned)
        .ok_or(FetchError::InvalidUtf8)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NativeTransportOutcome {
    Complete(NativeFetchResult),
    Redirect(Url),
}

/// Strict UTF-8 conversion of a retained body prefix. A truncated prefix may
/// end inside a multi-byte sequence; that incomplete tail is dropped.
fn native_body_text(mut body: Vec<u8>, truncated: bool) -> Result<String, FetchError> {
    if truncated
        && let Err(error) = std::str::from_utf8(&body)
        && error.error_len().is_none()
    {
        body.truncate(error.valid_up_to());
    }
    String::from_utf8(body).map_err(|_| FetchError::InvalidUtf8)
}

/// One pinned, redirect-disabled asynchronous HTTP exchange. The caller owns
/// the absolute deadline spanning DNS, approval, every redirect and body read.
pub(crate) async fn send_async(
    url: Url,
    request: &FetchRequest,
    addresses: &[SocketAddr],
    native: &NativeFetchLimits,
) -> Result<NativeTransportOutcome, FetchError> {
    let limits = FetchLimits::default();
    validate_header_limits(
        &request.headers,
        limits.request_header_max_count,
        limits.request_header_max_bytes,
        FetchError::RequestHeadersTooLarge,
    )?;
    if request
        .body
        .as_ref()
        .is_some_and(|b| b.len() > limits.request_body_max_bytes)
    {
        return Err(FetchError::RequestBodyTooLarge);
    }
    let host = url.host_str().ok_or(FetchError::MissingHost)?;
    let proxy = if request.direct {
        None
    } else {
        super::web_proxy::proxy_for_url(&url)?
    };
    if addresses.is_empty() && proxy.is_none() {
        return Err(FetchError::DestinationDenied);
    }
    let connect_timeout = native.connect_timeout;
    // Header/body caps are compile-time defaults. The pinned client also bakes in the idle-read, connect and total bounds, so they
    // are part of the cache key alongside the host and the proxy.
    let key = format!(
        "{host}|{}|{}|{}|{}",
        native.read_timeout.as_millis(),
        native.total_timeout.as_millis(),
        connect_timeout.as_millis(),
        proxy.as_deref().unwrap_or("")
    );
    let client = if let Some(client) = ASYNC_CLIENTS.lookup(&key, addresses) {
        client
    } else {
        // A cache miss builds a fresh client, which synchronously parses the
        // host's TLS/CA store (hundreds of milliseconds, more under CPU
        // contention). Run that on the blocking pool instead of this task's
        // own async worker thread: a worker thread tied up by it cannot poll
        // anything else on that runtime, including this same exchange's
        // cancellation check or a sibling exchange's timers.
        let host_owned = host.to_string();
        let addresses_owned = addresses.to_vec();
        let (read_timeout, total_timeout) = (native.read_timeout, native.total_timeout);
        let proxy_owned = proxy.clone();
        let built = tokio::task::spawn_blocking(move || {
            let mut builder = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_gzip()
                .no_brotli()
                .no_zstd()
                .no_deflate()
                .pool_max_idle_per_host(POOL_MAX_IDLE_PER_HOST)
                .pool_idle_timeout(POOL_IDLE_TIMEOUT)
                .connect_timeout(connect_timeout)
                .read_timeout(read_timeout)
                .timeout(total_timeout)
                .user_agent(concat!("mini-agent-web/", env!("CARGO_PKG_VERSION")));
            builder = match &proxy_owned {
                Some(proxy) => builder.proxy(super::web_proxy::proxy_config(proxy)?),
                None => builder.no_proxy(),
            };
            if !addresses_owned.is_empty() {
                builder = builder.resolve_to_addrs(&host_owned, &addresses_owned);
            }
            builder
                .build()
                .map_err(|e| FetchError::ClientBuild(e.to_string()))
        })
        .await
        .map_err(|_| FetchError::ClientBuild("client build task panicked".to_string()))??;
        ASYNC_CLIENTS.insert(&key, addresses, built)
    };
    // Accept-Encoding is host-controlled (callers cannot set it) and lists
    // only the codings `native_decode_coding` bounds.
    let mut builder = client
        .request(request.method.clone(), url.clone())
        .headers(request.headers.clone())
        .header(reqwest::header::ACCEPT_ENCODING, "gzip, deflate");
    if let Some(accept) = request.accept {
        builder = builder.header(reqwest::header::ACCEPT, accept);
    }
    if let Some(body) = &request.body {
        builder = builder.body(body.clone());
    }
    let mut response = builder.send().await.map_err(map_reqwest_error)?;
    validate_header_limits(
        response.headers(),
        limits.response_header_max_count,
        limits.response_header_max_bytes,
        FetchError::ResponseHeadersTooLarge,
    )?;
    if is_followable_redirect(response.status()) {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .ok_or(FetchError::InvalidRedirect)?
            .to_str()
            .map_err(|_| FetchError::InvalidRedirect)?;
        return Ok(NativeTransportOutcome::Redirect(
            url.join(location)
                .map_err(|_| FetchError::InvalidRedirect)?,
        ));
    }
    let coding = native_content_coding(response.headers())?;
    let content_type = native_media_type(response.headers());
    let charset = native_charset(response.headers());
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let pdf = native.accept_pdf
        && (200..300).contains(&status)
        && content_type.as_deref() == Some("application/pdf");
    if native.skip_binary_body && !pdf && !is_textual_content_type(content_type.as_deref()) {
        return Ok(NativeTransportOutcome::Complete(NativeFetchResult {
            status,
            text: String::new(),
            truncated_at: None,
            content_type,
            binary: true,
            pdf: None,
            retry_after,
        }));
    }
    let cap = native.body_max_bytes;
    if !native.truncate_body && response.content_length().is_some_and(|n| n > cap as u64) {
        return Err(FetchError::ResponseBodyTooLarge);
    }
    let mut body = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = response.chunk().await.map_err(map_reqwest_error)? {
        if body.len().saturating_add(chunk.len()) > cap {
            if !native.truncate_body {
                return Err(FetchError::ResponseBodyTooLarge);
            }
            // Retain exactly the cap and stop reading; the rest is never
            // buffered. Dropping the response closes the connection.
            body.extend_from_slice(&chunk[..cap - body.len()]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    let (body, truncated) = match coding {
        Some(coding) => native_decode_coding(coding, &body, cap, native.truncate_body, truncated)?,
        None => (body, truncated),
    };
    if pdf {
        return Ok(NativeTransportOutcome::Complete(NativeFetchResult {
            status,
            text: String::new(),
            truncated_at: truncated.then_some(cap),
            content_type,
            binary: true,
            pdf: (!truncated).then_some(body),
            retry_after,
        }));
    }
    let html = content_type
        .as_deref()
        .is_none_or(|t| t == "text/html" || t == "application/xhtml+xml");
    let text = native_decode_text(body, charset.as_deref(), html, truncated, native.lossy_text)?;
    Ok(NativeTransportOutcome::Complete(NativeFetchResult {
        status,
        text,
        truncated_at: truncated.then_some(cap),
        content_type,
        binary: false,
        pdf: None,
        retry_after,
    }))
}

#[derive(Clone)]
pub(crate) struct NativeWebClient {
    policy: FetchPolicy,
    limits: NativeFetchLimits,
    permission: Option<super::PermCheck>,
    ask_tx: Option<super::AskSender>,
    #[cfg(test)]
    pub(crate) test_resolution: Option<(Vec<SocketAddr>, Vec<SocketAddr>)>,
    /// Successive DNS answers (the last repeats), overriding `test_resolution`'s
    /// approved answer.
    #[cfg(test)]
    pub(crate) test_resolution_queue: Option<Arc<std::sync::Mutex<Vec<Vec<SocketAddr>>>>>,
    #[cfg(test)]
    pub(crate) test_transport_http: bool,
}

impl NativeWebClient {
    pub(crate) fn new(
        policy: FetchPolicy,
        permission: Option<super::PermCheck>,
        ask_tx: Option<super::AskSender>,
    ) -> Self {
        let mut policy = policy;
        policy.strip_fragments = true;
        Self {
            policy,
            limits: NativeFetchLimits::default(),
            permission,
            ask_tx,
            #[cfg(test)]
            test_resolution: None,
            #[cfg(test)]
            test_resolution_queue: None,
            #[cfg(test)]
            test_transport_http: false,
        }
    }

    /// Replace the native body/timeout bounds for this client.
    pub(crate) fn with_limits(mut self, limits: NativeFetchLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Lists the user's `web-fetch-local-origins` (see [`LocalOrigin`]).
    pub(crate) fn with_local_origins(mut self, origins: Option<&[String]>) -> Self {
        self.policy = self.policy.with_local_origins(origins);
        self
    }

    /// Whether `url` is a listed local origin (kept on `http://`, reachable
    /// at loopback/private addresses after approval).
    pub(crate) fn admits_local_origin(&self, url: &Url) -> bool {
        self.policy.local_origin_matches(url)
    }

    /// Whether plaintext `http://` fetches are permitted by policy.
    pub(crate) fn allows_http(&self) -> bool {
        self.policy.allow_http
    }

    /// Whether a response cached for `raw_url` may be served without a new
    /// request: the URL passes the fetch policy and the permission policy
    /// allows it outright (never prompts, never turns a denial into a hit).
    pub(crate) async fn authorize_cached(&self, raw_url: &str, tool: &str) -> bool {
        let Ok(url) = self.policy.authorize(raw_url) else {
            return false;
        };
        let Some(permission) = &self.permission else {
            return true;
        };
        let mut guard = permission.lock().unwrap_or_else(|e| e.into_inner());
        matches!(
            guard.check(tool, url.as_str()),
            crate::permission::checker::CheckResult::Allowed
        )
    }

    #[cfg(all(test, feature = "acp"))]
    pub(crate) fn configure_permissions_for_test(
        &mut self,
        permission: Option<super::PermCheck>,
        ask_tx: Option<super::AskSender>,
    ) {
        self.permission = permission;
        self.ask_tx = ask_tx;
    }

    #[cfg(test)]
    pub(crate) fn with_permissions_for_test(
        mut self,
        permission: Option<super::PermCheck>,
        ask_tx: Option<super::AskSender>,
    ) -> Self {
        self.permission = permission;
        self.ask_tx = ask_tx;
        self
    }

    #[cfg(test)]
    pub(crate) fn permission_for_test(&self) -> super::PermCheck {
        self.permission
            .clone()
            .expect("fixture must configure permission")
    }

    async fn resolve(&self, url: &Url) -> Result<Vec<SocketAddr>, FetchError> {
        #[cfg(test)]
        if let Some(queue) = &self.test_resolution_queue {
            let mut queue = queue.lock().unwrap();
            return Ok(if queue.len() > 1 {
                queue.remove(0)
            } else {
                queue[0].clone()
            });
        }
        #[cfg(test)]
        if let Some((approved, _)) = &self.test_resolution {
            return Ok(approved.clone());
        }
        let host = url.host_str().ok_or(FetchError::MissingHost)?.to_owned();
        let port = url.port_or_known_default().ok_or(FetchError::MissingPort)?;
        if let Ok(address) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(address, port)]);
        }
        tokio::time::timeout(FETCH_DNS_TIMEOUT, async move {
            let permit = process_dns_budget()
                .acquire_owned()
                .await
                .map_err(|_| FetchError::DnsResolutionFailed)?;
            crate::agent::runner::spawn_blocking_scoped(move || {
                let _permit = permit;
                resolve_os_addresses(&host, port)
            })
            .await
            .map_err(|_| FetchError::DnsResolutionFailed)?
        })
        .await
        .map_err(|_| FetchError::TimedOut)?
    }

    /// A dropped/cancelled native request cannot dispatch later: approval and
    /// socket exchange are in this future; only the bounded OS resolver can
    /// outlive it, retaining its semaphore permit and turn ownership.
    pub(crate) async fn execute(
        &self,
        raw_url: &str,
        request: &FetchRequest,
        tool: &str,
        follow: bool,
    ) -> Result<(Url, NativeFetchResult), super::ToolError> {
        let started = std::time::Instant::now();
        let budget = NetworkBudget::new(self.limits.total_timeout);
        let work = async {
            let mut retried = false;
            let mut url = self.policy.authorize(raw_url).map_err(native_error)?;
            // Origin admitted to local destinations on the previous hop; only a
            // same-origin redirect may keep that admission.
            let mut local_admitted: Option<FetchOrigin> = None;
            for redirects in 0..=FETCH_MAX_REDIRECTS {
                if url.as_str().len() > NATIVE_MAX_URL_BYTES {
                    return Err(super::ToolError::Msg(
                        "web URL exceeds the 8192-byte normalized URL limit".into(),
                    ));
                }
                let is_local = self.policy.local_origin_matches(&url)
                    && (redirects == 0 || local_admitted == fetch_origin(&url).ok());
                local_admitted = if is_local {
                    fetch_origin(&url).ok()
                } else {
                    None
                };
                // A deny rule on the tool or the unresolved URL refuses before
                // any DNS lookup so a denied call cannot leak data in the host
                // name. Ask prompts still resolve first: the approval key
                // includes the destinations.
                if self.permission.as_ref().is_some_and(|perm| {
                    perm.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .call_is_denied(tool, url.as_str())
                }) {
                    super::check_perm_with_suggestion(
                        &self.permission,
                        &self.ask_tx,
                        tool,
                        url.as_str(),
                        None,
                    )
                    .await?;
                }
                let mut reprompts = 0;
                let addresses = loop {
                    // Behind an environment proxy the proxy resolves DNS names,
                    // so there is nothing to pin: screen the name instead and
                    // leave the destination set empty (see `web_proxy`). A
                    // listed local origin always connects directly.
                    let proxied_name = !is_local
                        && super::web_proxy::proxied_dns_name(&url).map_err(native_error)?;
                    let addresses = if proxied_name {
                        super::web_proxy::validate_proxied_host_name(
                            url.host_str()
                                .ok_or(FetchError::MissingHost)
                                .map_err(native_error)?,
                        )
                        .map_err(native_error)?;
                        Vec::new()
                    } else {
                        let mut addresses = self.resolve(&url).await.map_err(native_error)?;
                        addresses.sort_unstable();
                        addresses.dedup();
                        if is_local {
                            validate_local_destinations(&addresses).map_err(native_error)?;
                        } else {
                            validate_public_destinations(&addresses).map_err(native_error)?;
                        }
                        addresses
                    };
                    // The approval includes the normalized URL and complete
                    // answer. A host-wide grant never skips DNS/redirect
                    // validation.
                    let key = if proxied_name {
                        format!("{} destinations=[via-proxy]", url.as_str())
                    } else {
                        format!(
                            "{} destinations=[{}]",
                            url.as_str(),
                            addresses
                                .iter()
                                .map(SocketAddr::to_string)
                                .collect::<Vec<_>>()
                                .join(",")
                        )
                    };
                    let origin_scope = crate::permission::pattern::web_origin_pattern(&url);
                    // The human wait does not count against the network
                    // deadline; it has its own, longer bound.
                    let prompt_started = tokio::time::Instant::now();
                    {
                        let _paused = budget.pause();
                        tokio::time::timeout(
                            self.limits.approval_timeout,
                            super::check_perm_with_suggestion(
                                &self.permission,
                                &self.ask_tx,
                                tool,
                                &key,
                                Some(origin_scope),
                            ),
                        )
                        .await
                        .map_err(|_| {
                            super::ToolError::Msg(format!(
                                "{tool}: the approval prompt expired after {} seconds without an answer; no request was sent. Ask again if you still want this fetch.",
                                self.limits.approval_timeout.as_secs()
                            ))
                        })??;
                    }
                    if crate::agent::runner::current_work_scope_is_cancelled() {
                        return Err(native_error(FetchError::Cancelled));
                    }
                    // A long wait can outlive the DNS answer that was approved:
                    // resolve again and ask again only if the set changed.
                    if !proxied_name && prompt_started.elapsed() > FETCH_REVALIDATE_AFTER {
                        let mut again = self.resolve(&url).await.map_err(native_error)?;
                        again.sort_unstable();
                        again.dedup();
                        if again != addresses {
                            reprompts += 1;
                            if reprompts > FETCH_MAX_REPROMPTS {
                                return Err(super::ToolError::Msg(
                                    "web destination addresses kept changing while waiting for approval; try again".into(),
                                ));
                            }
                            continue;
                        }
                    }
                    break addresses;
                };
                #[cfg(test)]
                let addresses = self
                    .test_resolution
                    .as_ref()
                    .map(|(_, transport)| transport.clone())
                    .unwrap_or(addresses);
                let send_url = url.clone();
                #[cfg(test)]
                let send_url = if self.test_transport_http {
                    let mut local = send_url;
                    local.set_scheme("http").unwrap();
                    local.set_port(Some(addresses[0].port())).unwrap();
                    local
                } else {
                    send_url
                };
                let hop_request;
                let request = if is_local {
                    hop_request = FetchRequest {
                        direct: true,
                        ..request.clone()
                    };
                    &hop_request
                } else {
                    request
                };
                let mut outcome =
                    send_async(send_url.clone(), request, &addresses, &self.limits).await;
                if self.limits.retry_transient
                    && !retried
                    && request.method == reqwest::Method::GET
                    && let Some(delay) = transient_retry_delay(&outcome)
                {
                    retried = true;
                    let remaining = self.limits.total_timeout.saturating_sub(started.elapsed());
                    // Only retry when the wait leaves time for the second try.
                    if delay < remaining / 2 {
                        tokio::time::sleep(delay).await;
                        outcome = send_async(send_url, request, &addresses, &self.limits).await;
                    }
                }
                match outcome.map_err(native_error)? {
                    NativeTransportOutcome::Complete(result) => return Ok((url, result)),
                    NativeTransportOutcome::Redirect(next) => {
                        if !follow || request.method != reqwest::Method::GET {
                            return Err(native_error(FetchError::RedirectReplayDenied));
                        }
                        if redirects == FETCH_MAX_REDIRECTS {
                            return Err(native_error(FetchError::TooManyRedirects));
                        }
                        if !request.headers.is_empty()
                            && fetch_origin(&url).map_err(native_error)?
                                != fetch_origin(&next).map_err(native_error)?
                        {
                            return Err(native_error(FetchError::CrossOriginRedirectDenied));
                        }
                        url = self.policy.authorize(next.as_str()).map_err(native_error)?;
                    }
                }
            }
            Err(native_error(FetchError::TooManyRedirects))
        };
        tokio::pin!(work);
        // The deadline spans DNS, redirects and the body, but stops while a
        // permission prompt is open (`NetworkBudget::pause`).
        let bounded = async {
            loop {
                let deadline = budget.deadline();
                tokio::select! { biased;
                    result = &mut work => return result,
                    () = budget.changed.notified() => {}
                    () = async {
                        match deadline {
                            Some(deadline) => tokio::time::sleep_until(deadline).await,
                            None => std::future::pending().await,
                        }
                    } => {
                        if budget.expired() {
                            return Err(native_error(FetchError::TimedOut));
                        }
                    }
                }
            }
        };
        tokio::select! { biased;
            _ = crate::agent::runner::current_work_scope_cancelled() => Err(native_error(FetchError::Cancelled)),
            result = bounded => result,
        }
    }
}

/// A prompt that stayed open longer than this triggers a fresh DNS resolution
/// before dispatch, so the connection still goes to the approved address set.
const FETCH_REVALIDATE_AFTER: Duration = Duration::from_secs(3);
/// Times the destination set may change while the user answers before the
/// fetch gives up.
const FETCH_MAX_REPROMPTS: usize = 2;

/// Remaining network time for one exchange. It runs down like a deadline but
/// freezes while an approval prompt is open, so a slow human cannot expire it.
struct NetworkBudget {
    state: std::sync::Mutex<BudgetState>,
    changed: tokio::sync::Notify,
}

struct BudgetState {
    deadline: tokio::time::Instant,
    /// Time left when paused; `None` while running.
    paused_remaining: Option<Duration>,
}

struct BudgetPause<'a>(&'a NetworkBudget);

impl Drop for BudgetPause<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(remaining) = state.paused_remaining.take() {
            state.deadline = tokio::time::Instant::now() + remaining;
        }
        drop(state);
        self.0.changed.notify_one();
    }
}

impl NetworkBudget {
    fn new(total: Duration) -> Self {
        Self {
            state: std::sync::Mutex::new(BudgetState {
                deadline: tokio::time::Instant::now() + total,
                paused_remaining: None,
            }),
            changed: tokio::sync::Notify::new(),
        }
    }
    /// Stops the clock until the returned guard drops.
    fn pause(&self) -> BudgetPause<'_> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.paused_remaining.is_none() {
            state.paused_remaining = Some(
                state
                    .deadline
                    .saturating_duration_since(tokio::time::Instant::now()),
            );
        }
        drop(state);
        self.changed.notify_one();
        BudgetPause(self)
    }
    /// The running deadline, or `None` while paused.
    fn deadline(&self) -> Option<tokio::time::Instant> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.paused_remaining.is_none().then_some(state.deadline)
    }
    fn expired(&self) -> bool {
        self.deadline()
            .is_some_and(|deadline| deadline <= tokio::time::Instant::now())
    }
}

/// Longest `Retry-After` honored for the single transient retry.
const MAX_RETRY_DELAY: Duration = Duration::from_secs(10);
const DEFAULT_RETRY_DELAY: Duration = Duration::from_millis(500);

/// The wait before the one bounded retry, if this outcome is transient: HTTP
/// 429/502/503/504 or a connection-level failure (timeouts are not retried).
fn transient_retry_delay(outcome: &Result<NativeTransportOutcome, FetchError>) -> Option<Duration> {
    match outcome {
        Ok(NativeTransportOutcome::Complete(result))
            if matches!(result.status, 429 | 502 | 503 | 504) =>
        {
            Some(
                result
                    .retry_after
                    .unwrap_or(DEFAULT_RETRY_DELAY)
                    .min(MAX_RETRY_DELAY),
            )
        }
        Err(FetchError::RequestFailed(_)) => Some(DEFAULT_RETRY_DELAY),
        _ => None,
    }
}

fn native_error(error: FetchError) -> super::ToolError {
    // Transport diagnostics may contain URLs or backend detail. Do not expose
    // backend strings, response error bodies or credentials to the model.
    let message = match error {
        FetchError::DestinationDenied => "fetch destination is not a public network address (loopback, private and cloud-metadata ranges are blocked). To check a local dev server, ask the user to list its origin in web-fetch-local-origins in their user config, or use the shell tool (curl) when the sandbox allows it".to_string(),
        FetchError::ClientBuild(_) => "web HTTP client setup failed".to_string(),
        FetchError::RequestFailed(_) => "web HTTP request failed".to_string(),
        other => other.to_string(),
    };
    super::ToolError::Msg(message)
}

#[cfg(test)]
pub(crate) mod web_http_tests {
    use super::*;

    #[test]
    fn pinned_client_cache_reuses_only_for_the_exact_host_and_destination_set() {
        let cache = PinnedClientCache::<u32>::new(2);
        let a: SocketAddr = "203.0.113.1:443".parse().unwrap();
        let b: SocketAddr = "198.51.100.2:443".parse().unwrap();
        let built = std::cell::Cell::new(0);
        let get = |host: &str, addresses: &[SocketAddr]| -> u32 {
            cache
                .get_or_build(host, addresses, || -> Result<u32, ()> {
                    built.set(built.get() + 1);
                    Ok(built.get())
                })
                .unwrap()
        };
        let first = get("example.test", &[a, b]);
        assert_eq!(
            get("example.test", &[b, a, a]),
            first,
            "same set, any order"
        );
        assert_eq!(built.get(), 1);
        // A different answer for the same host must never reuse the pinned client.
        assert_ne!(get("example.test", &[a]), first);
        assert_ne!(get("other.test", &[a, b]), first);
        assert_eq!(built.get(), 3);
        // Capacity is bounded: the least recently used entry is evicted.
        assert_ne!(get("example.test", &[a, b]), first);
        assert_eq!(built.get(), 4);
        // A failed build is not cached.
        let failed: Result<u32, &str> = cache.get_or_build("bad.test", &[a], || Err("no"));
        assert!(failed.is_err());
        assert!(
            cache
                .get_or_build("bad.test", &[a], || -> Result<u32, ()> { Ok(99) })
                .is_ok_and(|client| client == 99)
        );
    }

    use std::io::{Read, Write};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// Owned loopback peer with bounded socket reads/writes and unconditional
    /// thread settlement. No network-policy production bypass is configured.
    pub(crate) struct Peer {
        pub(crate) address: SocketAddr,
        pub(crate) requests: Arc<Mutex<Vec<String>>>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Peer {
        pub(crate) fn new(responses: Vec<String>) -> Self {
            Self::new_bytes(responses.into_iter().map(String::into_bytes).collect())
        }
        pub(crate) fn new_bytes(responses: Vec<Vec<u8>>) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let captured = requests.clone();
            let stop = Arc::new(AtomicBool::new(false));
            let stopping = stop.clone();
            let thread = std::thread::spawn(move || {
                let end = Instant::now() + Duration::from_secs(15);
                let mut responses = responses.into_iter();
                while !stopping.load(Ordering::Acquire) && Instant::now() < end {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            // Darwin can inherit the listener's nonblocking
                            // status. Large bodies need the bounded write
                            // timeout, rather than a partial WouldBlock write.
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            socket
                                .set_write_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            let mut bytes = Vec::new();
                            let mut buffer = [0; 4096];
                            while bytes.len() < 300_000 {
                                match socket.read(&mut buffer) {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                                }
                                if let Some(header_end) =
                                    bytes.windows(4).position(|x| x == b"\r\n\r\n")
                                {
                                    let headers = String::from_utf8_lossy(&bytes[..header_end])
                                        .to_ascii_lowercase();
                                    let length = headers
                                        .lines()
                                        .find_map(|l| {
                                            l.strip_prefix("content-length:")
                                                .and_then(|s| s.trim().parse::<usize>().ok())
                                        })
                                        .unwrap_or(0);
                                    if bytes.len() >= header_end + 4 + length {
                                        break;
                                    }
                                }
                            }
                            captured
                                .lock()
                                .unwrap()
                                .push(String::from_utf8_lossy(&bytes).into_owned());
                            if let Some(response) = responses.next() {
                                if response.is_empty() {
                                    while !stopping.load(Ordering::Acquire) && Instant::now() < end
                                    {
                                        std::thread::sleep(Duration::from_millis(5));
                                    }
                                } else {
                                    let _ = socket.write_all(&response);
                                }
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5))
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                address,
                requests,
                stop,
                thread: Some(thread),
            }
        }
        pub(crate) fn response(body: &str) -> String {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        }
        pub(crate) fn count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
    }
    impl Drop for Peer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(thread) = self.thread.take() {
                thread.join().unwrap();
            }
        }
    }
    pub(crate) fn allowed_permission() -> super::super::PermCheck {
        Arc::new(Mutex::new(
            crate::permission::checker::PermissionChecker::new(
                &crate::permission::PermissionConfigs::default(),
                crate::permission::SecurityMode::Yolo,
                None,
                None,
            )
            .unwrap(),
        ))
    }
    pub(crate) fn fixture_client(peer: &Peer) -> NativeWebClient {
        let mut client = NativeWebClient::new(
            FetchPolicy::from_settings(None, true),
            Some(allowed_permission()),
            None,
        );
        client.test_resolution = Some((
            vec![SocketAddr::new(
                "93.184.216.34".parse().unwrap(),
                peer.address.port(),
            )],
            vec![peer.address],
        ));
        client
    }
    #[tokio::test]
    async fn web_http_pinned_native_exchange_and_private_denial_use_actual_loopback_peer() {
        let peer = Peer::new(vec![Peer::response("héllo")]);
        let client = fixture_client(&peer);
        let (_, page) = client
            .execute(
                &format!("http://fixture.invalid:{}/docs", peer.address.port()),
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap();
        assert_eq!(page.text, "héllo");
        assert_eq!(page.status, 200);
        assert_eq!(peer.count(), 1);
        let mut denied = client.clone();
        denied.test_resolution = Some((vec![peer.address], vec![peer.address]));
        let error = denied
            .execute(
                "http://fixture.invalid/private",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not a public network address"));
        assert_eq!(peer.count(), 1);
    }
    /// A deny rule refuses on the unresolved URL: the host here cannot
    /// resolve, so reaching DNS would surface a resolution error instead of
    /// the permission denial (mini-agent-z50uo).
    #[tokio::test]
    async fn web_http_deny_rule_refuses_before_dns_resolution() {
        let peer = Peer::new(vec![]);
        let mut client = fixture_client(&peer);
        client.test_resolution = None;
        client.test_resolution_queue = None;
        let configs =
            crate::permission::PermissionConfigs::from(crate::permission::PermissionConfig {
                deny_entries: Some([("web_fetch".to_owned(), vec!["*".to_owned()])].into()),
                ..Default::default()
            });
        let checker = Arc::new(Mutex::new(
            crate::permission::checker::PermissionChecker::new(
                &configs,
                crate::permission::SecurityMode::Standard,
                None,
                None,
            )
            .unwrap(),
        ));
        let client = client.with_permissions_for_test(Some(checker), None);
        let error = client
            .execute(
                "https://secret-data.never-resolves.invalid/x",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.to_lowercase().contains("dns"), "{error}");
        assert!(!error.contains("resolve"), "{error}");
        assert!(error.to_lowercase().contains("den"), "{error}");
        assert_eq!(peer.count(), 0);
    }
    #[tokio::test]
    async fn web_http_sequential_fetches_reuse_one_keep_alive_connection() {
        use std::sync::atomic::AtomicUsize;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (accepted_in, stop_in) = (accepted.clone(), stop.clone());
        let server = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(15);
            let mut handlers = Vec::new();
            while !stop_in.load(Ordering::Acquire) && Instant::now() < end {
                match listener.accept() {
                    Ok((mut socket, _)) => {
                        accepted_in.fetch_add(1, Ordering::SeqCst);
                        let stop = stop_in.clone();
                        handlers.push(std::thread::spawn(move || {
                            socket.set_nonblocking(false).unwrap();
                            socket
                                .set_read_timeout(Some(Duration::from_millis(100)))
                                .unwrap();
                            let mut bytes = Vec::new();
                            let mut buffer = [0; 1024];
                            while !stop.load(Ordering::Acquire) {
                                match socket.read(&mut buffer) {
                                    Ok(0) => break,
                                    Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                                    Err(error)
                                        if matches!(
                                            error.kind(),
                                            std::io::ErrorKind::WouldBlock
                                                | std::io::ErrorKind::TimedOut
                                        ) =>
                                    {
                                        continue;
                                    }
                                    Err(_) => break,
                                }
                                while let Some(end) =
                                    bytes.windows(4).position(|x| x == b"\r\n\r\n")
                                {
                                    bytes.drain(..end + 4);
                                    // Keep-alive: no `Connection: close`.
                                    let _ = socket.write_all(
                                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
                                    );
                                }
                            }
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => break,
                }
            }
            for handler in handlers {
                let _ = handler.join();
            }
        });
        let mut client = NativeWebClient::new(
            FetchPolicy::from_settings(None, true),
            Some(allowed_permission()),
            None,
        );
        client.test_resolution = Some((
            vec![SocketAddr::new(
                "93.184.216.34".parse().unwrap(),
                address.port(),
            )],
            vec![address],
        ));
        for _ in 0..2 {
            let (_, page) = client
                .execute(
                    &format!("http://keepalive.invalid:{}/docs", address.port()),
                    &FetchRequest::get(),
                    "web_fetch",
                    true,
                )
                .await
                .unwrap();
            assert_eq!(page.text, "ok");
        }
        let connections = accepted.load(Ordering::SeqCst);
        stop.store(true, Ordering::Release);
        server.join().unwrap();
        assert_eq!(
            connections, 1,
            "second fetch must reuse the pooled connection"
        );
    }
    #[tokio::test]
    async fn web_http_native_redirect_reauthorizes_and_rejects_credentials_and_loops() {
        let redirect = "HTTP/1.1 302 Found\r\nLocation: https://user:secret@evil.invalid/a\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
        let peer = Peer::new(vec![redirect]);
        let client = fixture_client(&peer);
        let error = client
            .execute(
                "http://fixture.invalid/a",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("embedded credentials"));
        assert_eq!(peer.count(), 1);
        let redirect="HTTP/1.1 302 Found\r\nLocation: /again\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string();
        let peer = Peer::new(vec![redirect; 7]);
        let client = fixture_client(&peer);
        let error = client
            .execute(
                "http://fixture.invalid/a",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("redirect limit"));
        assert_eq!(peer.count(), 6);
    }
    #[tokio::test]
    async fn web_http_native_wire_caps_encoding_utf8_and_credential_redirect_denial() {
        for (response, expected) in [
            (Peer::response(&"x".repeat(FETCH_RESPONSE_BODY_MAX_BYTES+1)),"response body exceeds"),
            ("HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Encoding: br\r\nConnection: close\r\n\r\nx".into(),"content encoding"),
            ("HTTP/1.1 302 Found\r\nLocation: https://evil.invalid/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into(),"replay a non-GET"),
        ] {
            let peer=Peer::new(vec![response]);let client=fixture_client(&peer);
            let request=FetchRequest::try_new("POST", &[("x-api-key".into(),"owned-secret".into())],Some("{}".into())).unwrap();
            let message=client.execute("http://fixture.invalid/search",&request,"web_search",false).await.unwrap_err().to_string();
            assert!(message.contains(expected),"{message}"); assert!(!message.contains("owned-secret"));assert_eq!(peer.count(),1);
        }
    }
    // mini-agent-85nur: an unusable proxy variable fails the call closed
    // (naming the variable) instead of silently connecting directly.
    #[tokio::test]
    async fn web_http_unusable_env_proxy_fails_closed_without_direct_connection() {
        use super::super::web_proxy::{ProxyEnv, set_test_proxy_env};
        let peer = Peer::new(vec![Peer::response("direct")]);
        let env = ProxyEnv::from_lookup(|name| {
            (name == "ALL_PROXY").then(|| "socks4://127.0.0.1:1080".to_owned())
        });
        let client = NativeWebClient::new(
            FetchPolicy::from_settings(None, true),
            Some(allowed_permission()),
            None,
        );
        let _guard = set_test_proxy_env(env);
        let error = client
            .execute(
                "http://docs.unresolvable-name.test/page",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .expect_err("unusable proxy must not fall back to direct");
        assert_eq!(peer.count(), 0);
        let message = format!("{error:?}");
        assert!(message.contains("ALL_PROXY"), "{message}");
        assert!(
            message.contains("refusing a direct connection"),
            "{message}"
        );
        assert!(!message.contains("127.0.0.1"), "{message}");
    }
    // mini-agent-788z5: a name behind an environment proxy is sent to the
    // proxy (absolute-form request), unresolved locally; NO_PROXY and loopback
    // stay direct; local-looking names are refused before any I/O.
    #[tokio::test]
    async fn web_http_env_proxy_receives_name_destinations_without_local_dns() {
        use super::super::web_proxy::{ProxyEnv, set_test_proxy_env};
        let proxy = Peer::new(vec![Peer::response("via proxy")]);
        let env = ProxyEnv::from_lookup(|name| {
            (name == "HTTP_PROXY").then(|| format!("http://{}", proxy.address))
        });
        let client = NativeWebClient::new(
            FetchPolicy::from_settings(None, true),
            Some(allowed_permission()),
            None,
        );
        let guard = set_test_proxy_env(env);
        let (_, page) = client
            .execute(
                "http://docs.unresolvable-name.test/page?q=1",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .expect("proxied fetch");
        assert_eq!(page.text, "via proxy");
        let seen = proxy.requests.lock().unwrap()[0].clone();
        assert!(
            seen.starts_with("GET http://docs.unresolvable-name.test/page?q=1 HTTP/1.1"),
            "{seen}"
        );
        for local in [
            "http://localhost/",
            "http://printer.local/",
            "http://intranet/",
        ] {
            let before = proxy.count();
            let denied = client
                .execute(local, &FetchRequest::get(), "web_fetch", true)
                .await;
            assert!(denied.is_err(), "{local}");
            assert_eq!(proxy.count(), before, "{local} reached the proxy");
        }
        drop(guard);
        // Without a proxy the unresolvable name fails locally, never via proxy.
        let before = proxy.count();
        let direct = client
            .execute(
                "http://docs.unresolvable-name.test/",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await;
        assert!(direct.is_err());
        assert_eq!(proxy.count(), before);
    }
    #[cfg(all(feature = "js", feature = "sandbox"))]
    #[test]
    fn web_http_js_transport_routes_through_given_proxy() {
        let proxy = Peer::new(vec![Peer::response("js via proxy")]);
        let transport = FetchTransport::with_proxy(
            FetchLimits::default(),
            None,
            Some(&format!("http://{}", proxy.address)),
        )
        .unwrap();
        let request = FetchRequest::get();
        let outcome = transport
            .execute(
                Url::parse("http://js.unresolvable-name.test/x").unwrap(),
                &request,
                || false,
            )
            .unwrap();
        assert!(matches!(outcome, FetchTransportOutcome::Complete(_)));
        let seen = proxy.requests.lock().unwrap()[0].clone();
        assert!(
            seen.starts_with("GET http://js.unresolvable-name.test/x HTTP/1.1"),
            "{seen}"
        );
    }
    #[test]
    fn web_http_connect_timeout_scales_with_configured_total() {
        let default = NativeFetchLimits::default();
        assert_eq!(default.connect_timeout, FETCH_CONNECT_TIMEOUT);
        let scaled = NativeFetchLimits::default().with_total_timeout_secs(Some(300));
        assert_eq!(scaled.connect_timeout, Duration::from_secs(100));
        let short = NativeFetchLimits::default().with_total_timeout_secs(Some(1));
        assert_eq!(short.connect_timeout, Duration::from_secs(1));
        let normal = NativeFetchLimits::default().with_total_timeout_secs(None);
        assert_eq!(normal.connect_timeout, Duration::from_secs(10));
    }
    #[test]
    fn web_http_fragment_is_stripped_not_refused() {
        let strict = FetchPolicy::default();
        assert_eq!(
            strict.authorize("https://example.com/#x"),
            Err(FetchError::FragmentDenied)
        );
        let strip = FetchPolicy {
            strip_fragments: true,
            ..FetchPolicy::default()
        };
        let url = strip
            .authorize("https://example.com/docs?q=1#section-2")
            .unwrap();
        assert_eq!(url.as_str(), "https://example.com/docs?q=1");
        let mut exact = FetchPolicy::from_settings(Some(&["https://docs.rs".into()]), false);
        exact.strip_fragments = true;
        assert!(exact.authorize("https://docs.rs/a#frag").is_ok());
        // The fragment never lets a denied origin through.
        assert!(
            exact
                .authorize("https://evil.invalid/#https://docs.rs")
                .is_err()
        );
    }
    #[test]
    fn web_http_native_public_policy_and_request_scope_are_not_weakened_by_allow() {
        for url in [
            "file:///etc/passwd",
            "https://user:secret@example.com",
            "https://example.com./",
        ] {
            assert!(FetchPolicy::default().authorize(url).is_err());
        }
        assert!(
            FetchPolicy::default()
                .authorize("http://example.com/")
                .is_err()
        );
        let exact = FetchPolicy::from_settings(Some(&["https://docs.rs".into()]), false);
        assert!(exact.authorize("https://docs.rs/a?q=1").is_ok());
        assert!(exact.authorize("https://docs.rs.evil.invalid/a").is_err());
        assert!(
            FetchPolicy::from_settings(Some(&[]), false)
                .authorize("https://docs.rs/")
                .is_err()
        );
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "168.63.129.16",
            "::ffff:168.63.129.16",
            "10.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(
                validate_public_destinations(&[SocketAddr::new(ip.parse().unwrap(), 443)]).is_err()
            );
        }
        assert!(
            FetchRequest::try_new(
                "GET",
                &[("authorization".into(), "Bearer secret".into())],
                None
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod web_permission_cancel_tests {
    use super::web_http_tests::{Peer, fixture_client};
    use super::*;
    use crate::permission::checker::{CheckResult, PermissionChecker};
    use crate::permission::{Action, PermissionConfig, PermissionConfigs, SecurityMode, ToolPerm};
    fn permission(config: PermissionConfig, mode: SecurityMode) -> super::super::PermCheck {
        Arc::new(std::sync::Mutex::new(
            PermissionChecker::new(&PermissionConfigs::from(config), mode, None, None).unwrap(),
        ))
    }
    #[test]
    fn web_permission_network_defaults_and_explicit_deny_remain_authoritative() {
        for name in ["web_fetch", "web_search"] {
            for (mode, expected) in [
                (SecurityMode::Standard, CheckResult::Ask),
                (SecurityMode::Guarded, CheckResult::Ask),
                (SecurityMode::Restrictive, CheckResult::Ask),
                (
                    SecurityMode::ReadOnly,
                    CheckResult::Denied("Tool not allowed in read-only mode".into()),
                ),
                (
                    SecurityMode::PlanWrite,
                    CheckResult::Denied("Tool not allowed in planwrite mode".into()),
                ),
            ] {
                let checker = permission(PermissionConfig::default(), mode);
                let actual = checker
                    .lock()
                    .unwrap()
                    .check(name, "https://docs.rs/a destinations=[93.184.216.34:443]");
                match expected {
                    CheckResult::Ask => assert_eq!(actual, CheckResult::Ask),
                    _ => assert!(
                        matches!(actual, CheckResult::Denied(_)),
                        "{mode:?}: {actual:?}"
                    ),
                }
            }
            let config = PermissionConfig {
                web_fetch: Some(ToolPerm::Simple(Action::Deny)),
                web_search: Some(ToolPerm::Simple(Action::Deny)),
                ..Default::default()
            };
            let checker = permission(config, SecurityMode::Yolo);
            assert!(matches!(
                checker.lock().unwrap().check(name, "https://docs.rs/"),
                CheckResult::Denied(_)
            ));
        }
    }
    #[tokio::test]
    async fn web_permission_first_host_approval_scopes_exact_origin_and_cancellation_installs_no_grant()
     {
        let peer = Peer::new(vec![Peer::response("one"), Peer::response("two")]);
        let mut client = fixture_client(&peer);
        let permissions = permission(PermissionConfig::default(), SecurityMode::Standard);
        let (tx, mut rx) = tokio::sync::mpsc::channel(2);
        client.permission = Some(permissions.clone());
        client.ask_tx = Some(tx);
        let get_request = FetchRequest::get();
        let request = client.execute(
            "http://fixture.invalid/one",
            &get_request,
            "web_fetch",
            true,
        );
        let approve = async {
            let ask = rx.recv().await.unwrap().into_permission();
            assert!(
                ask.input
                    .starts_with("http://fixture.invalid/one destinations=[")
            );
            assert_eq!(ask.tool.as_str(), "web_fetch");
            ask.reply
                .send(crate::permission::ask::UserDecision::AllowAlways(
                    ask.suggested_pattern.unwrap(),
                ))
                .unwrap();
        };
        let (result, ()) = tokio::join!(request, approve);
        assert_eq!(result.unwrap().1.text, "one");
        let second = client
            .execute(
                "http://fixture.invalid/two",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap();
        assert_eq!(second.1.text, "two");
        assert!(rx.try_recv().is_err());
        assert_eq!(peer.count(), 2);
        assert_eq!(
            permissions.lock().unwrap().check(
                "web_fetch",
                "http://fixture.invalid.evil/one destinations=[93.184.216.34:80]"
            ),
            CheckResult::Ask
        );
        let scope = crate::agent::runner::AgentWorkScope::new();
        let cancel = scope.cancellation_handle();
        let interrupted = async {
            scope
                .run(client.execute(
                    "http://other.invalid/three",
                    &FetchRequest::get(),
                    "web_fetch",
                    true,
                ))
                .await
        };
        let refuse = async {
            let ask = rx.recv().await.unwrap().into_permission();
            cancel.cancel();
            let _ = ask
                .reply
                .send(crate::permission::ask::UserDecision::AllowAlways(
                    ask.suggested_pattern.unwrap(),
                ));
        };
        let (result, ()) = tokio::join!(interrupted, refuse);
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert_eq!(peer.count(), 2);
        assert_eq!(
            permissions.lock().unwrap().check(
                "web_fetch",
                "http://other.invalid/three destinations=[93.184.216.34:80]"
            ),
            CheckResult::Ask
        );
    }
    #[tokio::test]
    async fn web_permission_headless_ask_and_redirect_denial_never_contact_disallowed_host() {
        let peer=Peer::new(vec!["HTTP/1.1 302 Found\r\nLocation: https://evil.invalid/a\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()]);
        let mut client = fixture_client(&peer);
        client.permission = Some(permission(
            PermissionConfig::default(),
            SecurityMode::Standard,
        ));
        assert!(
            client
                .execute(
                    "http://fixture.invalid/a",
                    &FetchRequest::get(),
                    "web_fetch",
                    true
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("non-interactive")
        );
        assert_eq!(peer.count(), 0);
        let config = PermissionConfig {
            web_fetch: Some(ToolPerm::Granular(std::collections::HashMap::from([
                ("http://fixture.invalid/*".into(), Action::Allow),
                ("https://evil.invalid/*".into(), Action::Deny),
            ]))),
            ..Default::default()
        };
        client.permission = Some(permission(config, SecurityMode::Standard));
        assert!(
            client
                .execute(
                    "http://fixture.invalid/a",
                    &FetchRequest::get(),
                    "web_fetch",
                    true
                )
                .await
                .unwrap_err()
                .to_string()
                .contains("deny rule")
        );
        assert_eq!(peer.count(), 1);
    }
    #[tokio::test]
    async fn web_http_cancelled_stalled_socket_returns_without_unowned_network_work() {
        // `execute` builds a fresh TLS client for this never-seen-before
        // host, synchronously parsing the host CA store (hundreds of
        // milliseconds, more under CPU contention) before it can even
        // connect. Size the "peer has seen the connection" wait relative to
        // a standalone measurement of that cost instead of a fixed budget
        // contention can exceed, the same way the absolute-deadline test
        // does.
        let setup = std::time::Instant::now();
        drop(reqwest::Client::builder().no_proxy().build().unwrap());
        let setup = setup.elapsed();
        let peer_wait = setup * 4 + Duration::from_secs(2);

        let peer = Peer::new(vec![String::new()]);
        let client = fixture_client(&peer);
        let scope = crate::agent::runner::AgentWorkScope::new();
        let worker = scope.clone();
        let task = tokio::spawn(async move {
            worker
                .run(client.execute(
                    "http://fixture.invalid/stalled",
                    &FetchRequest::get(),
                    "web_fetch",
                    true,
                ))
                .await
        });
        tokio::time::timeout(peer_wait, async {
            while peer.count() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!("peer never saw the connection within {peer_wait:?} (TLS setup {setup:?})")
        });
        scope.cancellation_handle().cancel();
        let message = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err()
            .to_string();
        assert!(message.contains("cancelled"));
        assert_eq!(peer.count(), 1);
        tokio::time::timeout(Duration::from_secs(1), scope.wait_idle())
            .await
            .unwrap();
        assert_eq!(scope.active_children(), 0);
    }
    #[tokio::test]
    async fn web_http_cancelled_os_dns_lookup_keeps_permit_and_turn_until_actual_closure_retires() {
        let (scope, started, release) =
            crate::agent::runner::AgentWorkScope::new_with_blocking_test_gate();
        let client = NativeWebClient::new(
            FetchPolicy::from_settings(None, true),
            Some(web_http_tests::allowed_permission()),
            None,
        );
        let worker = scope.clone();
        let task = tokio::spawn(async move {
            worker
                .run(client.execute("http://localhost/", &FetchRequest::get(), "web_fetch", true))
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if started.try_recv().is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(scope.active_children(), 1);
        scope.cancellation_handle().cancel();
        assert!(
            task.await
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("cancelled")
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(20), scope.wait_idle())
                .await
                .is_err()
        );
        drop(release);
        tokio::time::timeout(Duration::from_secs(2), scope.wait_idle())
            .await
            .unwrap();
        assert_eq!(scope.active_children(), 0);
    }
}

#[cfg(test)]
mod web_opaque_and_literal_tests {
    use super::*;
    use crate::permission::checker::{CheckResult, PermissionChecker};
    use crate::permission::{PermissionConfigs, SecurityMode};
    #[test]
    fn web_permission_plain_config_and_opaque_nonpath_allowalways_semantics_are_preserved() {
        let mut checker = PermissionChecker::new(
            &PermissionConfigs::from(crate::permission::PermissionConfig {
                default: Some(crate::permission::Action::Ask),
                ..Default::default()
            }),
            SecurityMode::Standard,
            None,
            None,
        )
        .unwrap();
        for tool in ["shell", "js/fetch", "mcp_tool", "web_fetch", "web_search"] {
            let authored = "https://*.example/**";
            checker.add_session_allowlist(tool.into(), authored);
            assert_eq!(checker.check(tool, authored), CheckResult::Allowed);
            assert_eq!(
                checker.check(tool, "https://docs.example/a"),
                CheckResult::Ask
            );
            checker.add_session_allowlist(tool.into(), "mini-agent-literal-web-origin-v1:zz");
            assert_eq!(
                checker.check(tool, "https://malformed.example/a"),
                CheckResult::Ask
            );
        }
        let encoded = crate::permission::pattern::web_origin_pattern(
            &Url::parse("https://docs.rs/").unwrap(),
        );
        checker.add_session_allowlist("js/fetch".into(), &encoded);
        assert_eq!(
            checker.check(
                "js/fetch",
                "https://docs.rs/a destinations=[93.184.216.34:443]"
            ),
            CheckResult::Ask
        );
        checker.add_session_allowlist("web_fetch".into(), &encoded);
        assert_eq!(
            checker.check(
                "web_fetch",
                "https://docs.rs/a destinations=[93.184.216.34:443]"
            ),
            CheckResult::Allowed
        );
        assert_eq!(
            checker.check(
                "web_fetch",
                "https://docs.rs:8443/a destinations=[93.184.216.34:8443]"
            ),
            CheckResult::Ask
        );
        let mut restored = PermissionChecker::new(
            &PermissionConfigs::default(),
            SecurityMode::Standard,
            None,
            None,
        )
        .unwrap();
        restored.load_session_allowlist(&[
            ("web_fetch".into(), encoded.clone()),
            ("js/fetch".into(), encoded),
        ]);
        assert_eq!(
            restored.check(
                "web_fetch",
                "https://docs.rs/other destinations=[93.184.216.34:443]"
            ),
            CheckResult::Allowed
        );
        assert_eq!(
            restored.check(
                "web_fetch",
                "https://docs.rs.evil/other destinations=[93.184.216.34:443]"
            ),
            CheckResult::Ask
        );
        assert_eq!(
            restored.check(
                "js/fetch",
                "https://docs.rs/other destinations=[93.184.216.34:443]"
            ),
            CheckResult::Ask
        );
    }
    #[tokio::test]
    async fn web_http_literal_ipv6_resolution_skips_dns_and_private_mapped_forms_are_denied() {
        let client = NativeWebClient::new(
            FetchPolicy::default(),
            Some(web_http_tests::allowed_permission()),
            None,
        );
        let url = Url::parse("https://[2606:4700:4700::1111]/").unwrap();
        let addresses = client.resolve(&url).await.unwrap();
        assert_eq!(
            addresses,
            vec![SocketAddr::new(
                "2606:4700:4700::1111".parse().unwrap(),
                443
            )]
        );
        assert!(validate_public_destinations(&addresses).is_ok());
        let url = Url::parse("https://[::ffff:127.0.0.1]/").unwrap();
        assert!(validate_public_destinations(&client.resolve(&url).await.unwrap()).is_err());
    }
}

#[cfg(test)]
mod web_deadline_tests {
    use super::*;
    use web_http_tests::{Peer, fixture_client};
    /// Interactive-style checker: web calls ask.
    pub(super) fn standard_checker() -> super::super::PermCheck {
        std::sync::Arc::new(std::sync::Mutex::new(
            crate::permission::checker::PermissionChecker::new(
                &crate::permission::PermissionConfigs::default(),
                crate::permission::SecurityMode::Standard,
                None,
                None,
            )
            .unwrap(),
        ))
    }
    #[tokio::test]
    async fn web_http_approval_prompt_bound_expires_pending_approval_without_late_grant_or_dispatch()
     {
        let peer = Peer::new(vec![]);
        let mut client = fixture_client(&peer);
        let checker = standard_checker();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        client.ask_tx = Some(tx);
        client.permission = Some(checker.clone());
        client.limits.total_timeout = Duration::from_secs(60);
        client.limits.approval_timeout = Duration::from_millis(500);
        let request = FetchRequest::get();
        let fetch = client.execute("http://fixture.invalid/docs", &request, "web_fetch", true);
        let late = async {
            let mut ask = rx.recv().await.unwrap().into_permission();
            // Wait for the prompt bound to drop the receiver instead of sleeping
            // a fixed margin that a loaded runner can miss (mini-agent-h3o6r).
            tokio::time::timeout(Duration::from_secs(30), ask.reply.closed())
                .await
                .expect("the prompt bound must close the pending approval");
            assert!(
                ask.reply
                    .send(crate::permission::ask::UserDecision::AllowAlways(
                        ask.suggested_pattern.unwrap()
                    ))
                    .is_err()
            );
        };
        let (result, ()) = tokio::join!(fetch, late);
        let message = result.unwrap_err().to_string();
        assert!(message.contains("approval prompt expired"), "{message}");
        assert!(!message.contains("timed out"), "{message}");
        assert_eq!(peer.count(), 0);
        assert_eq!(
            checker.lock().unwrap().check(
                "web_fetch",
                "http://fixture.invalid/docs destinations=[93.184.216.34:80]"
            ),
            crate::permission::checker::CheckResult::Ask
        );
    }
    #[tokio::test]
    async fn web_http_slow_approval_past_the_network_deadline_still_dispatches_once() {
        // Size the network deadline to the measured TLS setup so only the
        // human wait, not client construction, can exceed it.
        let setup = std::time::Instant::now();
        drop(reqwest::Client::builder().no_proxy().build().unwrap());
        let total = setup.elapsed() * 4 + Duration::from_millis(500);
        let peer = Peer::new(vec![Peer::response("approved late")]);
        let mut client = fixture_client(&peer);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        client.ask_tx = Some(tx);
        client.permission = Some(standard_checker());
        client.limits.total_timeout = total;
        let request = FetchRequest::get();
        let fetch = client.execute("http://fixture.invalid/docs", &request, "web_fetch", true);
        let user = async {
            let ask = rx.recv().await.unwrap().into_permission();
            tokio::time::sleep(total + Duration::from_millis(400)).await;
            ask.reply
                .send(crate::permission::ask::UserDecision::AllowOnce)
                .unwrap();
        };
        let (result, ()) = tokio::join!(fetch, user);
        let (_, page) = result.expect("a reply after the network deadline must still dispatch");
        assert_eq!(page.text, "approved late");
        assert_eq!(peer.count(), 1);
    }
    #[tokio::test]
    async fn web_http_absolute_deadline_bounds_a_live_stalled_exchange() {
        // Each exchange synchronously builds a TLS client that parses the host
        // CA store before connecting. Corporate stores make that setup alone
        // take hundreds of milliseconds, so size the deadline to reach the
        // stalled peer and bound only the exchange beyond the measured setup.
        let setup = std::time::Instant::now();
        drop(reqwest::Client::builder().no_proxy().build().unwrap());
        let setup = setup.elapsed();
        let peer = Peer::new(vec![String::new()]);
        let mut client = fixture_client(&peer);
        client.limits.total_timeout = setup * 3 + Duration::from_millis(75);
        let before = std::time::Instant::now();
        let error = client
            .execute(
                "http://fixture.invalid/docs",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("timed out"));
        let elapsed = before.elapsed();
        assert!(
            elapsed < client.limits.total_timeout + setup + Duration::from_secs(1),
            "elapsed {elapsed:?} with TLS setup {setup:?}"
        );
        assert_eq!(peer.count(), 1);
    }
}

#[cfg(test)]
mod web_stream_body_tests {
    use super::*;
    use web_http_tests::Peer;

    #[tokio::test]
    async fn web_http_chunked_body_cap_and_non_utf8_are_rejected_on_actual_wire() {
        let body = vec![b'x'; FETCH_RESPONSE_BODY_MAX_BYTES + 1];
        let mut chunked = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
            body.len()
        )
        .into_bytes();
        chunked.extend(body);
        chunked.extend(b"\r\n0\r\n\r\n");
        let peer = Peer::new_bytes(vec![chunked]);
        let error = send_async(
            Url::parse(&format!(
                "http://fixture.invalid:{}/body",
                peer.address.port()
            ))
            .unwrap(),
            &FetchRequest::get(),
            &[peer.address],
            &NativeFetchLimits::default(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(error, FetchError::ResponseBodyTooLarge),
            "{error:?}"
        );
        assert_eq!(peer.count(), 1);

        let mut invalid =
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n".to_vec();
        invalid.push(0xff);
        let peer = Peer::new_bytes(vec![invalid]);
        let error = send_async(
            Url::parse(&format!(
                "http://fixture.invalid:{}/body",
                peer.address.port()
            ))
            .unwrap(),
            &FetchRequest::get(),
            &[peer.address],
            &NativeFetchLimits::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, FetchError::InvalidUtf8), "{error:?}");
        assert_eq!(peer.count(), 1);
    }
}

#[cfg(test)]
mod web_redirect_size_tests {
    use super::*;
    use web_http_tests::{Peer, fixture_client};

    #[tokio::test]
    async fn web_http_oversized_redirect_and_normalized_url_are_denied_before_second_dispatch() {
        let location = format!("/{}", "x".repeat(NATIVE_MAX_URL_BYTES));
        let peer = Peer::new(vec![format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )]);
        let client = fixture_client(&peer);
        let error = client
            .execute(
                "http://fixture.invalid/a",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, "web URL exceeds the 8192-byte normalized URL limit");
        assert_eq!(peer.count(), 1);

        // A bounded raw Unicode input can grow during URL percent encoding.
        let url = format!("http://fixture.invalid/{}", "é".repeat(2000));
        assert!(url.len() < NATIVE_MAX_URL_BYTES);
        let error = client
            .execute(&url, &FetchRequest::get(), "web_fetch", true)
            .await
            .unwrap_err()
            .to_string();
        assert_eq!(error, "web URL exceeds the 8192-byte normalized URL limit");
        assert_eq!(peer.count(), 1);
    }
}

#[cfg(test)]
mod web_absent_checker_tests {
    use super::*;
    use web_http_tests::{Peer, fixture_client};

    #[tokio::test]
    async fn web_http_operator_skip_uses_ordinary_permission_contract_and_keeps_url_guards() {
        let peer = Peer::new(vec![Peer::response("operator-authorized")]);
        let mut client = fixture_client(&peer);
        client.permission = None;
        let (_, response) = client
            .execute(
                "http://fixture.invalid/docs",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap();
        assert_eq!(response.text, "operator-authorized");
        assert_eq!(peer.count(), 1);
        let error = client
            .execute(
                "http://user:secret@fixture.invalid/docs",
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("embedded credentials"));
        assert_eq!(peer.count(), 1);
        client.test_resolution = None;
        let error = client
            .execute(
                &format!("http://{}/private", peer.address),
                &FetchRequest::get(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not a public network address"));
        assert_eq!(peer.count(), 1);
    }
}

#[cfg(test)]
mod web_local_and_reprompt_tests {
    use super::*;
    use web_http_tests::{Peer, fixture_client};

    fn get_request() -> &'static FetchRequest {
        static REQUEST: OnceLock<FetchRequest> = OnceLock::new();
        REQUEST.get_or_init(FetchRequest::get)
    }

    fn local_client(peer: &Peer, origins: &[&str]) -> NativeWebClient {
        let mut client = fixture_client(peer);
        let origins: Vec<String> = origins.iter().map(|o| (*o).to_owned()).collect();
        client.policy = FetchPolicy::from_settings(None, false).with_local_origins(Some(&origins));
        // The approved answer is the real loopback address of the fixture.
        client.test_resolution = Some((vec![peer.address], vec![peer.address]));
        client
    }

    #[test]
    fn local_origins_parse_exactly_and_reject_widening_forms() {
        let ok = |raw: &str| LocalOrigin::parse(raw).is_some();
        assert!(ok("http://localhost:3000"));
        assert!(ok("http://127.0.0.1:*"));
        assert!(ok("https://intranet.corp"));
        assert!(ok("http://[::1]:8080"));
        for bad in [
            "localhost:3000",
            "ftp://localhost:21",
            "http://localhost:3000/app",
            "http://user@localhost:3000",
            "http://localhost:3000?x=1",
            "http://localhost:3000:*",
            "*",
            "",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        let origin = LocalOrigin::parse("http://localhost:3000").unwrap();
        assert!(origin.matches(&Url::parse("http://localhost:3000/x").unwrap()));
        assert!(!origin.matches(&Url::parse("http://localhost:3001/").unwrap()));
        assert!(!origin.matches(&Url::parse("https://localhost:3000/").unwrap()));
        assert!(!origin.matches(&Url::parse("http://localhost.evil:3000/").unwrap()));
        let any_port = LocalOrigin::parse("http://127.0.0.1:*").unwrap();
        assert!(any_port.matches(&Url::parse("http://127.0.0.1:9/").unwrap()));
        assert!(!any_port.matches(&Url::parse("http://127.0.0.2:9/").unwrap()));
    }

    #[test]
    fn local_destinations_admit_loopback_and_private_but_never_metadata() {
        let ok =
            |ip: &str| validate_local_destinations(&[SocketAddr::new(ip.parse().unwrap(), 80)]);
        for allowed in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.9",
            "192.168.1.1",
            "::1",
            "fd00::1",
            "93.184.216.34",
        ] {
            assert!(ok(allowed).is_ok(), "{allowed}");
        }
        for denied in [
            "169.254.169.254",
            "169.254.0.1",
            "168.63.129.16",
            "::ffff:169.254.169.254",
            "::ffff:168.63.129.16",
            "0.0.0.0",
            "224.0.0.1",
            "fe80::1",
        ] {
            assert_eq!(ok(denied), Err(FetchError::DestinationDenied), "{denied}");
        }
        // A mixed answer with one metadata address is refused as a whole.
        assert!(
            validate_local_destinations(&[
                SocketAddr::new("127.0.0.1".parse().unwrap(), 80),
                SocketAddr::new("169.254.169.254".parse().unwrap(), 80),
            ])
            .is_err()
        );
        // The public check is unchanged.
        assert!(
            validate_public_destinations(&[SocketAddr::new("127.0.0.1".parse().unwrap(), 80)])
                .is_err()
        );
    }

    #[tokio::test]
    async fn local_origin_is_fetched_after_one_approval_and_http_is_kept() {
        let peer = Peer::new(vec![Peer::response("dev server")]);
        let origin = format!("http://fixture.invalid:{}", peer.address.port());
        let mut client = local_client(&peer, &[&origin]);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        client.ask_tx = Some(tx);
        client.permission = Some(web_deadline_tests::standard_checker());
        let url = format!("{origin}/status");
        let fetch = client.execute(&url, get_request(), "web_fetch", true);
        let user = async {
            let ask = rx.recv().await.unwrap().into_permission();
            assert!(
                ask.reply
                    .send(crate::permission::ask::UserDecision::AllowOnce)
                    .is_ok()
            );
        };
        let (result, ()) = tokio::join!(fetch, user);
        let (_, page) = result.unwrap();
        assert_eq!(page.text, "dev server");
        assert_eq!(peer.count(), 1);
        assert!(rx.try_recv().is_err(), "exactly one prompt");
    }

    #[tokio::test]
    async fn unlisted_loopback_stays_denied_with_the_setting_hint() {
        let peer = Peer::new(vec![]);
        let client = local_client(&peer, &["http://other.invalid:1"]);
        let url = format!("http://fixture.invalid:{}/", peer.address.port());
        // Not even http is allowed for an unlisted origin.
        let error = client
            .execute(&url, get_request(), "web_fetch", true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("scheme is not allowed"), "{error}");
        let mut client = local_client(&peer, &[]);
        client.policy.allow_http = true;
        let error = client
            .execute(&url, get_request(), "web_fetch", true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not a public network address"), "{error}");
        assert!(error.contains("web-fetch-local-origins"), "{error}");
        assert_eq!(peer.count(), 0);
    }

    #[tokio::test]
    async fn metadata_addresses_stay_denied_even_for_a_listed_origin() {
        let peer = Peer::new(vec![]);
        for ip in ["169.254.169.254", "168.63.129.16"] {
            let mut client = local_client(&peer, &[&format!("http://{ip}:*")]);
            client.test_resolution = Some((
                vec![SocketAddr::new(ip.parse().unwrap(), 80)],
                vec![peer.address],
            ));
            let error = client
                .execute(
                    &format!("http://{ip}/latest/meta-data"),
                    get_request(),
                    "web_fetch",
                    true,
                )
                .await
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("not a public network address"),
                "{ip}: {error}"
            );
        }
        assert_eq!(peer.count(), 0);
    }

    fn redirect(location: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
    }

    #[tokio::test]
    async fn public_origin_redirecting_into_a_local_origin_is_refused() {
        let peer = Peer::new(vec![]);
        let port = peer.address.port();
        let peer = Peer::new(vec![redirect(&format!(
            "http://local.invalid:{port}/inner"
        ))]);
        let port = peer.address.port();
        let mut client = local_client(&peer, &[&format!("http://local.invalid:{port}")]);
        client.policy.allow_http = true;
        let public: SocketAddr = SocketAddr::new("93.184.216.34".parse().unwrap(), port);
        let local = peer.address;
        client.test_resolution = Some((vec![], vec![peer.address]));
        client.test_resolution_queue = Some(Arc::new(std::sync::Mutex::new(vec![
            vec![public],
            vec![local],
        ])));
        let error = client
            .execute(
                &format!("http://public.invalid:{port}/start"),
                get_request(),
                "web_fetch",
                true,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("not a public network address"), "{error}");
        assert_eq!(peer.count(), 1, "only the public hop was contacted");
    }

    #[tokio::test]
    async fn same_origin_redirect_inside_a_local_origin_is_followed() {
        let peer = Peer::new(vec![]);
        drop(peer);
        let probe = Peer::new(vec![]);
        let port = probe.address.port();
        drop(probe);
        let peer = Peer::new(vec![redirect("/final"), Peer::response("final page")]);
        let port2 = peer.address.port();
        let _ = port;
        let origin = format!("http://local.invalid:{port2}");
        let client = local_client(&peer, &[&origin]);
        let (_, page) = client
            .execute(&format!("{origin}/start"), get_request(), "web_fetch", true)
            .await
            .unwrap();
        assert_eq!(page.text, "final page");
        assert_eq!(peer.count(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn long_prompt_re_resolves_and_re_asks_only_when_the_destination_set_changed() {
        let peer = Peer::new(vec![]);
        let mut client = fixture_client(&peer);
        let a = SocketAddr::new("93.184.216.34".parse().unwrap(), 80);
        let b = SocketAddr::new("93.184.216.35".parse().unwrap(), 80);
        client.test_resolution = Some((vec![a], vec![peer.address]));
        client.test_resolution_queue =
            Some(Arc::new(std::sync::Mutex::new(vec![vec![a], vec![b]])));
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        client.ask_tx = Some(tx);
        client.permission = Some(web_deadline_tests::standard_checker());
        let fetch = client.execute(
            "http://fixture.invalid/docs",
            get_request(),
            "web_fetch",
            true,
        );
        let user = async {
            let first = rx.recv().await.unwrap().into_permission();
            assert!(first.input.contains("93.184.216.34"), "{}", first.input);
            tokio::time::sleep(Duration::from_secs(5)).await;
            first
                .reply
                .send(crate::permission::ask::UserDecision::AllowOnce)
                .unwrap();
            let second = rx.recv().await.unwrap().into_permission();
            assert!(second.input.contains("93.184.216.35"), "{}", second.input);
            second
                .reply
                .send(crate::permission::ask::UserDecision::Deny)
                .unwrap();
        };
        let (result, ()) = tokio::join!(fetch, user);
        assert!(result.is_err());
        assert_eq!(peer.count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn unchanged_destination_set_after_a_long_prompt_is_not_asked_again() {
        let peer = Peer::new(vec![]);
        let mut client = fixture_client(&peer);
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        client.ask_tx = Some(tx);
        client.permission = Some(web_deadline_tests::standard_checker());
        // The transport target refuses connections, so nothing real is awaited
        // after approval; a second prompt would show up in `rx`.
        client.test_resolution = Some((
            vec![SocketAddr::new("93.184.216.34".parse().unwrap(), 80)],
            vec!["127.0.0.1:1".parse().unwrap()],
        ));
        let fetch = client.execute(
            "http://fixture.invalid/docs",
            get_request(),
            "web_fetch",
            true,
        );
        let user = async {
            let first = rx.recv().await.unwrap().into_permission();
            tokio::time::sleep(Duration::from_secs(12)).await;
            first
                .reply
                .send(crate::permission::ask::UserDecision::AllowOnce)
                .unwrap();
        };
        let (result, ()) = tokio::join!(fetch, user);
        let error = result.unwrap_err().to_string();
        assert!(!error.contains("timed out"), "{error}");
        assert!(
            rx.try_recv().is_err(),
            "no second prompt for an unchanged set"
        );
    }
}

#[cfg(test)]
mod web_socks_tests {
    use super::*;
    use std::io::{Read, Write};
    use web_http_tests::Peer;

    fn get_request() -> &'static FetchRequest {
        static REQUEST: OnceLock<FetchRequest> = OnceLock::new();
        REQUEST.get_or_init(FetchRequest::get)
    }

    /// Minimal SOCKS5 server: no auth, CONNECT only. It records the requested
    /// target (address type and host) and relays to `upstream` regardless.
    struct Socks5 {
        address: SocketAddr,
        seen: Arc<std::sync::Mutex<Vec<(u8, String)>>>,
        stop: Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }
    impl Socks5 {
        fn new(upstream: SocketAddr) -> Self {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let address = listener.local_addr().unwrap();
            let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (seen_in, stop_in) = (seen.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                let end = Instant::now() + Duration::from_secs(15);
                while !stop_in.load(std::sync::atomic::Ordering::Acquire) && Instant::now() < end {
                    let Ok((mut client, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    client.set_nonblocking(false).unwrap();
                    client
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let mut head = [0u8; 2];
                    client.read_exact(&mut head).unwrap();
                    let mut methods = vec![0u8; usize::from(head[1])];
                    client.read_exact(&mut methods).unwrap();
                    client.write_all(&[5, 0]).unwrap();
                    let mut request = [0u8; 4];
                    client.read_exact(&mut request).unwrap();
                    let host = match request[3] {
                        1 => {
                            let mut ip = [0u8; 4];
                            client.read_exact(&mut ip).unwrap();
                            std::net::Ipv4Addr::from(ip).to_string()
                        }
                        3 => {
                            let mut len = [0u8; 1];
                            client.read_exact(&mut len).unwrap();
                            let mut name = vec![0u8; usize::from(len[0])];
                            client.read_exact(&mut name).unwrap();
                            String::from_utf8(name).unwrap()
                        }
                        other => panic!("unexpected address type {other}"),
                    };
                    let mut port = [0u8; 2];
                    client.read_exact(&mut port).unwrap();
                    seen_in.lock().unwrap().push((request[3], host));
                    let mut target = std::net::TcpStream::connect(upstream).unwrap();
                    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
                    let (mut c2, mut t2) =
                        (client.try_clone().unwrap(), target.try_clone().unwrap());
                    let up = std::thread::spawn(move || {
                        let _ = std::io::copy(&mut c2, &mut t2);
                        let _ = t2.shutdown(std::net::Shutdown::Write);
                    });
                    let _ = std::io::copy(&mut target, &mut client);
                    let _ = up.join();
                }
            });
            Self {
                address,
                seen,
                stop,
                thread: Some(thread),
            }
        }
    }
    impl Drop for Socks5 {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn env(var: &str, value: String) -> super::super::web_proxy::ProxyEnv {
        super::super::web_proxy::ProxyEnv::from_lookup(|name| (name == var).then(|| value.clone()))
    }

    async fn through(scheme: &str) -> (Vec<(u8, String)>, String) {
        let peer = Peer::new(vec![Peer::response("via socks")]);
        let socks = Socks5::new(peer.address);
        let _guard = super::super::web_proxy::set_test_proxy_env(env(
            "ALL_PROXY",
            format!("{scheme}://127.0.0.1:{}", socks.address.port()),
        ));
        let client = web_http_tests::fixture_client(&peer);
        let (_, page) = client
            .execute(
                "http://fixture.invalid/docs",
                get_request(),
                "web_fetch",
                true,
            )
            .await
            .unwrap();
        let seen = socks.seen.lock().unwrap().clone();
        (seen, page.text)
    }

    #[tokio::test]
    async fn socks5h_proxy_receives_the_host_name_and_carries_the_request() {
        let (seen, text) = through("socks5h").await;
        assert_eq!(text, "via socks");
        assert_eq!(seen, vec![(3, "fixture.invalid".to_owned())]);
    }

    #[tokio::test]
    async fn socks5_proxy_receives_the_locally_resolved_pinned_address() {
        let (seen, text) = through("socks5").await;
        assert_eq!(text, "via socks");
        assert_eq!(seen, vec![(1, "127.0.0.1".to_owned())]);
    }

    #[test]
    fn only_socks5h_defers_name_resolution_to_the_proxy() {
        let url = Url::parse("https://example.com/").unwrap();
        for (scheme, deferred) in [("socks5h", true), ("socks5", false), ("http", true)] {
            let _guard = super::super::web_proxy::set_test_proxy_env(env(
                "ALL_PROXY",
                format!("{scheme}://127.0.0.1:1080"),
            ));
            assert_eq!(
                super::super::web_proxy::proxied_dns_name(&url),
                Ok(deferred),
                "{scheme}"
            );
        }
    }
}
