//! Guarded, paced fetching for crawl requests.

use super::{
    fetcher::{FetchError, FetchOptions, FetchedPage, PageFetcher},
    scope::{CrawlScope, ScopeError, normalize_url},
};
use robotstxt::DefaultMatcher;
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::Mutex,
    time::{Instant, sleep_until},
};
use url::Url;

const MAX_REDIRECTS: usize = 5;
const ROBOTS_TTL: Duration = Duration::from_secs(3600);
const FAILURE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum PolicyError {
    Scope(ScopeError),
    Fetch(FetchError),
    RobotsDenied,
    RobotsUnavailable(String),
    InvalidRedirect,
    RedirectLimit,
    RedirectLoop,
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scope(error) => write!(f, "{error}"),
            Self::Fetch(error) => write!(f, "{error}"),
            Self::RobotsDenied => write!(f, "robots.txt disallows this URL"),
            Self::RobotsUnavailable(reason) => write!(f, "robots.txt unavailable: {reason}"),
            Self::InvalidRedirect => write!(f, "redirect has no valid location"),
            Self::RedirectLimit => write!(f, "redirect limit exceeded"),
            Self::RedirectLoop => write!(f, "redirect loop detected"),
        }
    }
}

impl Error for PolicyError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Scope(error) => Some(error),
            Self::Fetch(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ScopeError> for PolicyError {
    fn from(error: ScopeError) -> Self {
        Self::Scope(error)
    }
}
impl From<FetchError> for PolicyError {
    fn from(error: FetchError) -> Self {
        Self::Fetch(error)
    }
}

#[derive(Clone)]
enum Robots {
    Allow,
    Rules(Arc<str>),
    Unavailable(String),
}

#[derive(Default)]
struct State {
    robots: HashMap<String, (Instant, Robots)>,
    robots_locks: HashMap<String, Arc<Mutex<()>>>,
}

type HostClocks = HashMap<String, Arc<Mutex<Option<Instant>>>>;

/// Shared request spacing for independently scoped fetchers.
#[derive(Clone)]
pub struct RequestPacer {
    delay: Duration,
    hosts: Arc<Mutex<HostClocks>>,
}

impl RequestPacer {
    pub fn new(delay: Duration) -> Self {
        Self {
            delay,
            hosts: Arc::default(),
        }
    }

    async fn pace(&self, url: &Url) {
        if self.delay.is_zero() {
            return;
        }
        let host = url
            .host_str()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let clock = self.hosts.lock().await.entry(host).or_default().clone();
        let mut last = clock.lock().await;
        if let Some(previous) = *last {
            sleep_until(previous + self.delay).await;
        }
        *last = Some(Instant::now());
    }
}

/// Fetches only in-scope URLs, checking robots and pacing every HTTP request.
/// Requests are paced per host. Robots results are cached per origin.
pub struct PolicyFetcher {
    scope: CrawlScope,
    fetcher: PageFetcher,
    robots_fetcher: PageFetcher,
    agent: String,
    pacer: RequestPacer,
    state: Mutex<State>,
}

impl PolicyFetcher {
    pub fn new(
        scope: CrawlScope,
        options: FetchOptions,
        delay: Duration,
    ) -> Result<Self, FetchError> {
        Self::with_pacer(scope, options, RequestPacer::new(delay))
    }

    pub fn with_pacer(
        scope: CrawlScope,
        options: FetchOptions,
        pacer: RequestPacer,
    ) -> Result<Self, FetchError> {
        let agent = options
            .user_agent
            .split('/')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        if agent.is_empty()
            || !agent
                .chars()
                .all(|c| c.is_ascii_alphabetic() || c == '-' || c == '_')
        {
            return Err(FetchError::InvalidOptions(
                "user agent must begin with a robots product token",
            ));
        }
        let mut robots_options = options.clone();
        robots_options.max_body_bytes = robots_options.max_body_bytes.min(512 * 1024);
        let fetcher = PageFetcher::for_crawl(options, scope.destination_policy())?;
        let robots_fetcher = PageFetcher::for_crawl(robots_options, scope.destination_policy())?;
        Ok(Self {
            scope,
            fetcher,
            robots_fetcher,
            agent,
            pacer,
            state: Mutex::new(State::default()),
        })
    }

    async fn request(&self, fetcher: &PageFetcher, url: &Url) -> Result<FetchedPage, FetchError> {
        self.pace(url).await;
        fetcher.fetch(url.as_str()).await
    }

    async fn pace(&self, url: &Url) {
        self.pacer.pace(url).await;
    }

    /// Open a binary response after applying the same scope, robots, redirect
    /// and pacing checks used for pages. The caller must bound the stream.
    pub async fn open_media(&self, url: &Url) -> Result<(Url, reqwest::Response), PolicyError> {
        let mut current = normalize_url(url);
        let mut visited = HashSet::new();
        for hop in 0..=MAX_REDIRECTS {
            self.scope.check(&current, 0)?;
            if !visited.insert(current.clone()) {
                return Err(PolicyError::RedirectLoop);
            }
            self.check_robots(&current).await?;
            self.pace(&current).await;
            let response = self.fetcher.response(current.as_str()).await?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECTS {
                    return Err(PolicyError::RedirectLimit);
                }
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                current = resolve_redirect(&current, location)?;
            } else if !response.status().is_success() {
                return Err(FetchError::Status {
                    url: current.to_string(),
                    status,
                    retry_after: None,
                }
                .into());
            } else {
                return Ok((current, response));
            }
        }
        Err(PolicyError::RedirectLimit)
    }

    async fn cached_robots(&self, origin: &str) -> Option<Robots> {
        self.state
            .lock()
            .await
            .robots
            .get(origin)
            .filter(|(expires, _)| *expires > Instant::now())
            .map(|(_, robots)| robots.clone())
    }

    /// Robots redirects can cross origins. Validate every destination and
    /// apply the resulting rules to the origin that requested robots.txt.
    async fn fetch_robots(&self, url: Url) -> Result<Robots, PolicyError> {
        let mut current = normalize_url(&url);
        let mut visited = HashSet::new();
        for hop in 0..=MAX_REDIRECTS {
            self.scope.check_robots_destination(&current)?;
            if !visited.insert(current.clone()) {
                return Err(PolicyError::RedirectLoop);
            }
            match self.request(&self.robots_fetcher, &current).await {
                Ok(page) => return Ok(Robots::Rules(page.body.into())),
                Err(FetchError::Status {
                    status: 404 | 410, ..
                }) => return Ok(Robots::Allow),
                Err(FetchError::Redirect { location, .. }) => {
                    if hop == MAX_REDIRECTS {
                        return Err(PolicyError::RedirectLimit);
                    }
                    current = resolve_redirect(&current, location)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(PolicyError::RedirectLimit)
    }

    async fn check_robots(&self, url: &Url) -> Result<(), PolicyError> {
        let origin = url.origin().ascii_serialization();
        let robots = if let Some(robots) = self.cached_robots(&origin).await {
            robots
        } else {
            // Coalesce requests for this origin without blocking other origins.
            let lock = self
                .state
                .lock()
                .await
                .robots_locks
                .entry(origin.clone())
                .or_default()
                .clone();
            let _guard = lock.lock().await;
            if let Some(robots) = self.cached_robots(&origin).await {
                robots
            } else {
                let robots_url = url
                    .join("/robots.txt")
                    .map_err(|_| PolicyError::InvalidRedirect)?;
                let robots = match self.fetch_robots(robots_url).await {
                    Ok(robots) => robots,
                    Err(error) => Robots::Unavailable(error.to_string()),
                };
                let ttl = if matches!(robots, Robots::Unavailable(_)) {
                    FAILURE_TTL
                } else {
                    ROBOTS_TTL
                };
                self.state
                    .lock()
                    .await
                    .robots
                    .insert(origin, (Instant::now() + ttl, robots.clone()));
                robots
            }
        };
        match robots {
            Robots::Allow => Ok(()),
            Robots::Unavailable(reason) => Err(PolicyError::RobotsUnavailable(reason)),
            Robots::Rules(body) => {
                let mut matcher = DefaultMatcher::default();
                if matcher.one_agent_allowed_by_robots(&body, &self.agent, url.as_str()) {
                    Ok(())
                } else {
                    Err(PolicyError::RobotsDenied)
                }
            }
        }
    }

    /// Each redirect is checked against scope and robots before it is requested.
    pub async fn fetch(&self, url: &Url, depth: u32) -> Result<FetchedPage, PolicyError> {
        self.scope.check(url, depth)?;
        let original = normalize_url(url);
        let mut current = original.clone();
        let mut visited = HashSet::new();
        for hop in 0..=MAX_REDIRECTS {
            self.scope.check(&current, depth)?;
            if !visited.insert(current.clone()) {
                return Err(PolicyError::RedirectLoop);
            }
            self.check_robots(&current).await?;
            match self.request(&self.fetcher, &current).await {
                Ok(mut page) => {
                    page.page_address = original.to_string();
                    return Ok(page);
                }
                Err(FetchError::Redirect { location, .. }) => {
                    if hop == MAX_REDIRECTS {
                        return Err(PolicyError::RedirectLimit);
                    }
                    current = resolve_redirect(&current, location)?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(PolicyError::RedirectLimit)
    }
}

fn resolve_redirect(current: &Url, location: Option<String>) -> Result<Url, PolicyError> {
    let location = location.ok_or(PolicyError::InvalidRedirect)?;
    current
        .join(&location)
        .map(|url| normalize_url(&url))
        .map_err(|_| PolicyError::InvalidRedirect)
}
