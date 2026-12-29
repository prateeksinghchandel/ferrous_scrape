//! URL and crawl boundary validation.

use serde::Serialize;
use std::{error::Error, fmt, net::IpAddr};
use url::{Host, Position, Url};

/// Private destinations require explicit authorization, such as for a local test site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DestinationPolicy {
    PublicOnly,
    AllowPrivate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeError {
    InvalidConfiguration(&'static str),
    UnsupportedScheme,
    Credentials,
    Origin,
    Path,
    Destination,
    Depth,
    Duplicate,
    PageLimit,
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "crawl scope rejected request: {self:?}")
    }
}
impl Error for ScopeError {}

/// Exact origins and path-segment prefixes allowed for a crawl.
#[derive(Debug, Clone, Serialize)]
pub struct CrawlScope {
    origins: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    redirect_origins: Vec<String>,
    paths: Vec<String>,
    max_depth: u32,
    max_pages: usize,
    destination: DestinationPolicy,
}

impl CrawlScope {
    /// Origins are taken from the supplied seed URLs. Empty paths allow all paths.
    pub fn new(
        seeds: &[Url],
        paths: Vec<String>,
        max_depth: u32,
        max_pages: usize,
        destination: DestinationPolicy,
    ) -> Result<Self, ScopeError> {
        if seeds.is_empty() || max_pages == 0 {
            return Err(ScopeError::InvalidConfiguration(
                "seeds and page limit are required",
            ));
        }
        let mut origins = Vec::new();
        for seed in seeds {
            validate_url(seed, destination)?;
            let origin = seed.origin().ascii_serialization();
            if !origins.contains(&origin) {
                origins.push(origin);
            }
        }
        let mut normalized_paths = Vec::new();
        for path in paths {
            if !path.starts_with('/')
                || path.contains(['?', '#', '%', '\\'])
                || path.split('/').any(|part| matches!(part, "." | ".."))
            {
                return Err(ScopeError::InvalidConfiguration(
                    "paths must be absolute unencoded segment prefixes",
                ));
            }
            let path = path.trim_end_matches('/');
            normalized_paths.push(if path.is_empty() {
                "/".into()
            } else {
                path.into()
            });
        }
        let scope = Self {
            origins,
            redirect_origins: Vec::new(),
            paths: normalized_paths,
            max_depth,
            max_pages,
            destination,
        };
        for seed in seeds {
            scope.check(seed, 0)?;
        }
        Ok(scope)
    }

    /// Add explicitly trusted origins for redirects and links on redirected pages.
    /// Each entry must be an HTTP(S) origin without a path, query or fragment.
    pub fn with_redirect_origins(mut self, origins: Vec<String>) -> Result<Self, ScopeError> {
        for value in origins {
            let origin = validate_redirect_origin(&value, self.destination)?;
            if !self.origins.contains(&origin) && !self.redirect_origins.contains(&origin) {
                self.redirect_origins.push(origin);
            }
        }
        Ok(self)
    }

    /// Robots redirects may cross origins, but must still pass destination checks.
    pub(super) fn check_robots_destination(&self, url: &Url) -> Result<(), ScopeError> {
        validate_url(url, self.destination)
    }

    pub fn check(&self, url: &Url, depth: u32) -> Result<(), ScopeError> {
        if depth > self.max_depth {
            return Err(ScopeError::Depth);
        }
        validate_url(url, self.destination)?;
        let origin = &url[..Position::BeforePath];
        if !self
            .origins
            .iter()
            .chain(&self.redirect_origins)
            .any(|allowed| allowed == origin)
        {
            return Err(ScopeError::Origin);
        }
        // Encoded separators or percent signs can be interpreted differently by servers.
        let path = url.path();
        if !self.paths.is_empty()
            && path.as_bytes().windows(3).any(|part| {
                part.eq_ignore_ascii_case(b"%2f")
                    || part.eq_ignore_ascii_case(b"%5c")
                    || part == b"%25"
            })
        {
            return Err(ScopeError::Path);
        }
        if !self.paths.is_empty()
            && !self.paths.iter().any(|prefix| {
                prefix == "/"
                    || path == prefix
                    || path
                        .strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
        {
            return Err(ScopeError::Path);
        }
        Ok(())
    }

    pub fn max_pages(&self) -> usize {
        self.max_pages
    }

    pub fn destination_policy(&self) -> DestinationPolicy {
        self.destination
    }
}

/// Validate and canonicalize an explicit HTTP(S) origin.
pub fn validate_redirect_origin(
    value: &str,
    destination: DestinationPolicy,
) -> Result<String, ScopeError> {
    let url = Url::parse(value).map_err(|_| {
        ScopeError::InvalidConfiguration("redirect origins must be valid HTTP(S) origins")
    })?;
    validate_url(&url, destination)?;
    let authority = value.split_once("://").map(|(_, rest)| rest);
    let suffix = authority.and_then(|rest| rest.find(['/', '?', '#', '\\']).map(|i| &rest[i..]));
    if authority.is_none()
        || !matches!(suffix, None | Some("/"))
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ScopeError::InvalidConfiguration(
            "redirect origins cannot contain paths, queries or fragments",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

fn validate_url(url: &Url, destination: DestinationPolicy) -> Result<(), ScopeError> {
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(ScopeError::UnsupportedScheme);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ScopeError::Credentials);
    }
    if destination == DestinationPolicy::PublicOnly {
        match url.host() {
            Some(Host::Ipv4(ip)) if !is_public_ip(ip.into()) => {
                return Err(ScopeError::Destination);
            }
            Some(Host::Ipv6(ip)) if !is_public_ip(ip.into()) => {
                return Err(ScopeError::Destination);
            }
            Some(Host::Domain(host))
                if host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
                    || host
                        .trim_end_matches('.')
                        .rsplit_once('.')
                        .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("localhost")) =>
            {
                return Err(ScopeError::Destination);
            }
            _ => {}
        }
    }
    Ok(())
}

/// Conservative public-address filter, also applied to resolved DNS answers.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 0
                || a == 10
                || a == 127
                || a >= 224
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192
                    && (b == 168 || (b == 0 && (c == 0 || c == 2)) || (b == 88 && c == 99)))
                || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
                || (a == 203 && b == 0 && c == 113))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            // Permit global unicast only, excluding documentation and transition ranges.
            (segments[0] & 0xe000) == 0x2000
                && segments[0] != 0x2002
                && !(segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0x0db8))
                && !(segments[0] == 0x3fff && (segments[1] & 0xf000) == 0)
        }
    }
}

/// Fetch identity keeps the query and removes the fragment.
pub fn normalize_url(url: &Url) -> Url {
    let mut normalized = url.clone();
    normalized.set_fragment(None);
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crawler::dedup::CrawlRegistry;

    fn scope() -> CrawlScope {
        CrawlScope::new(
            &[Url::parse("https://example.com/docs/start").unwrap()],
            vec!["/docs".into()],
            2,
            3,
            DestinationPolicy::PublicOnly,
        )
        .unwrap()
    }

    #[test]
    fn checks_exact_origins_segments_and_depth() {
        let scope = scope();
        for (url, depth, expected) in [
            ("https://example.com/docs", 2, Ok(())),
            ("https://example.com/docs/a", 1, Ok(())),
            ("https://example.com.evil/docs", 0, Err(ScopeError::Origin)),
            ("http://example.com/docs", 0, Err(ScopeError::Origin)),
            ("https://example.com:444/docs", 0, Err(ScopeError::Origin)),
            ("https://example.com/docsmith", 0, Err(ScopeError::Path)),
            ("https://example.com/docs/a%2fb", 0, Err(ScopeError::Path)),
            (
                "https://example.com/docs/%252e%252e",
                0,
                Err(ScopeError::Path),
            ),
            ("https://example.com/docs", 3, Err(ScopeError::Depth)),
            (
                "https://user@example.com/docs",
                0,
                Err(ScopeError::Credentials),
            ),
            (
                "mailto:a@example.com",
                0,
                Err(ScopeError::UnsupportedScheme),
            ),
        ] {
            assert_eq!(
                scope.check(&Url::parse(url).unwrap(), depth),
                expected,
                "{url}"
            );
        }
    }

    #[test]
    fn registry_preserves_queries_and_enforces_limit() {
        let scope = scope();
        let mut registry = CrawlRegistry::default();
        let url = |suffix: &str| Url::parse(&format!("https://example.com/docs/{suffix}")).unwrap();
        assert!(registry.register(&scope, &url("a#one"), 0).is_ok());
        assert_eq!(
            registry.register(&scope, &url("a#two"), 0),
            Err(ScopeError::Duplicate)
        );
        assert!(registry.register(&scope, &url("a?x=1"), 0).is_ok());
        assert!(registry.register(&scope, &url("a?x=2"), 0).is_ok());
        assert_eq!(
            registry.register(&scope, &url("b"), 0),
            Err(ScopeError::PageLimit)
        );
        assert_eq!(registry.len(), 3);
    }

    #[test]
    fn validates_explicit_redirect_origins_and_robots_destinations() {
        let seed = Url::parse("https://example.com/").unwrap();
        let scope = CrawlScope::new(&[seed], vec![], 2, 10, DestinationPolicy::PublicOnly).unwrap();
        for invalid in [
            "https://other.example/path",
            "https://other.example/?q=1",
            "https://user@other.example/",
            "http://127.0.0.1/",
            "file:///tmp/rules",
        ] {
            assert!(
                scope
                    .clone()
                    .with_redirect_origins(vec![invalid.into()])
                    .is_err(),
                "{invalid}"
            );
        }
        assert!(
            scope
                .check_robots_destination(&Url::parse("http://127.0.0.1/robots.txt").unwrap())
                .is_err()
        );
        let scope = scope
            .with_redirect_origins(vec!["https://other.example/".into()])
            .unwrap();
        assert!(
            scope
                .check(&Url::parse("https://other.example/page").unwrap(), 1)
                .is_ok()
        );
        assert!(
            scope
                .check(&Url::parse("https://unapproved.example/").unwrap(), 0)
                .is_err()
        );
    }

    #[test]
    fn blocks_nonpublic_destinations_by_default_policy() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "192.168.1.1",
            "192.0.2.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
            "2001:db8::1",
            "2002:7f00:1::",
        ] {
            assert!(!is_public_ip(address.parse().unwrap()), "{address}");
        }
        assert!(is_public_ip("8.8.8.8".parse().unwrap()));
        assert!(is_public_ip("2606:4700:4700::1111".parse().unwrap()));
        let seed = Url::parse("http://127.0.0.1/").unwrap();
        assert!(
            CrawlScope::new(
                std::slice::from_ref(&seed),
                vec![],
                0,
                1,
                DestinationPolicy::PublicOnly
            )
            .is_err()
        );
        assert!(CrawlScope::new(&[seed], vec![], 0, 1, DestinationPolicy::AllowPrivate).is_ok());
    }
}
