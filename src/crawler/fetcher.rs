use super::scope::{DestinationPolicy, is_public_ip};
use reqwest::{Client, dns, header, redirect};
use std::{
    error::Error,
    fmt,
    time::{Duration, SystemTime},
};

/// Settings for a reusable HTTP fetcher.
#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub timeout: Duration,
    pub user_agent: String,
    /// Maximum response body size in bytes.
    pub max_body_bytes: usize,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(15),
            user_agent: "FerrousScrape/0.1".into(),
            max_body_bytes: 8 * 1024 * 1024,
        }
    }
}

/// Response metadata and decoded text for a successfully fetched page.
#[derive(Debug)]
pub struct FetchedPage {
    pub page_address: String,
    pub status_code: u16,
    pub content_type: Option<String>,
    pub final_address: String,
    pub body: String,
}

/// Server guidance for when a request may be retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryAfter {
    Delay(Duration),
    Date(SystemTime),
}

impl RetryAfter {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
            let seconds = value.bytes().fold(0u64, |n, digit| {
                n.saturating_mul(10).saturating_add(u64::from(digit - b'0'))
            });
            Some(Self::Delay(Duration::from_secs(seconds)))
        } else {
            httpdate::parse_http_date(value).ok().map(Self::Date)
        }
    }

    pub fn delay_at(self, now: SystemTime) -> Duration {
        match self {
            Self::Delay(delay) => delay,
            Self::Date(date) => date.duration_since(now).unwrap_or_default(),
        }
    }
}

/// Errors returned by the fetcher. Redirects are surfaced for policy validation.
#[derive(Debug)]
pub enum FetchError {
    Http(reqwest::Error),
    Status {
        url: String,
        status: u16,
        retry_after: Option<RetryAfter>,
    },
    Redirect {
        url: String,
        status: u16,
        location: Option<String>,
    },
    UnsupportedContentType(String),
    BodyTooLarge {
        limit: usize,
    },
    InvalidOptions(&'static str),
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(error) => write!(f, "{error}"),
            Self::Status { url, status, .. } => write!(f, "{url} returned HTTP {status}"),
            Self::Redirect {
                url,
                status,
                location,
            } => {
                write!(f, "{url} returned HTTP {status} redirect to {location:?}")
            }
            Self::UnsupportedContentType(value) => write!(f, "unsupported content type {value}"),
            Self::BodyTooLarge { limit } => write!(f, "response body exceeds {limit} bytes"),
            Self::InvalidOptions(message) => write!(f, "invalid fetch options: {message}"),
        }
    }
}

impl Error for FetchError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for FetchError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error)
    }
}

/// Reuses a connection pool across requests. Redirects are never followed.
#[derive(Debug, Clone)]
pub struct PageFetcher {
    client: Client,
    max_body_bytes: usize,
}

impl PageFetcher {
    pub fn new(options: FetchOptions) -> Result<Self, FetchError> {
        Self::build(options, None)
    }

    pub(super) fn for_crawl(
        options: FetchOptions,
        destination: DestinationPolicy,
    ) -> Result<Self, FetchError> {
        Self::build(options, Some(destination))
    }

    fn build(
        options: FetchOptions,
        destination: Option<DestinationPolicy>,
    ) -> Result<Self, FetchError> {
        if options.timeout.is_zero() {
            return Err(FetchError::InvalidOptions("timeout must be positive"));
        }
        if options.max_body_bytes == 0 {
            return Err(FetchError::InvalidOptions("body limit must be positive"));
        }
        let mut builder = Client::builder()
            .timeout(options.timeout)
            .user_agent(options.user_agent)
            .redirect(redirect::Policy::none());
        if let Some(destination) = destination {
            // A proxy could resolve the target outside the destination policy.
            builder = builder.no_proxy();
            if destination == DestinationPolicy::PublicOnly {
                builder = builder.dns_resolver(std::sync::Arc::new(PublicResolver));
            }
        }
        let client = builder.build()?;
        Ok(Self {
            client,
            max_body_bytes: options.max_body_bytes,
        })
    }

    /// Open a response without following redirects. The policy layer validates
    /// each URL before calling this method.
    pub(super) async fn response(&self, url: &str) -> Result<reqwest::Response, FetchError> {
        Ok(self.client.get(url).send().await?)
    }

    /// Fetch text without following redirects. Missing content types are accepted.
    /// Invalid UTF-8 is replaced with the Unicode replacement character.
    pub async fn fetch(&self, url: &str) -> Result<FetchedPage, FetchError> {
        let mut response = self.client.get(url).send().await?;
        let status = response.status();
        let final_address = response.url().to_string();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            return Err(FetchError::Redirect {
                url: final_address,
                status: status.as_u16(),
                location,
            });
        }
        if !status.is_success() {
            return Err(FetchError::Status {
                url: final_address,
                status: status.as_u16(),
                retry_after: if matches!(status.as_u16(), 429 | 503) {
                    response
                        .headers()
                        .get(header::RETRY_AFTER)
                        .and_then(|value| value.to_str().ok())
                        .and_then(RetryAfter::parse)
                } else {
                    None
                },
            });
        }
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if let Some(value) = &content_type {
            let media_type = value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            if !media_type.starts_with("text/") && media_type != "application/xhtml+xml" {
                return Err(FetchError::UnsupportedContentType(value.clone()));
            }
        }
        if response
            .content_length()
            .is_some_and(|length| length > self.max_body_bytes as u64)
        {
            return Err(FetchError::BodyTooLarge {
                limit: self.max_body_bytes,
            });
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk.len() > self.max_body_bytes - body.len() {
                return Err(FetchError::BodyTooLarge {
                    limit: self.max_body_bytes,
                });
            }
            body.extend_from_slice(&chunk);
        }
        Ok(FetchedPage {
            page_address: url.to_owned(),
            status_code: status.as_u16(),
            content_type,
            final_address,
            body: String::from_utf8(body)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned()),
        })
    }
}

/// Convenience entry point for a single request. Reuse `PageFetcher` for multiple pages.
pub async fn load_text(url: &str) -> Result<FetchedPage, FetchError> {
    PageFetcher::new(FetchOptions::default())?.fetch(url).await
}

/// Resolve at connection time and reject the entire answer if any address is private.
/// Literal addresses are checked separately by CrawlScope.
struct PublicResolver;

impl dns::Resolve for PublicResolver {
    fn resolve(&self, name: dns::Name) -> dns::Resolving {
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "DNS returned a non-public address",
                )
                .into());
            }
            Ok(Box::new(addresses.into_iter()) as dns::Addrs)
        })
    }
}
