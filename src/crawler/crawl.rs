//! Incremental crawling over the guarded fetcher.

use super::{
    dedup::CrawlRegistry,
    fetcher::{FetchError, FetchOptions, FetchedPage},
    media::discover_media,
    parser::{ParsedPage, parse_document},
    policy::{PolicyError, PolicyFetcher, RequestPacer},
    queue::{CrawlQueue, CrawlTarget},
    scope::{CrawlScope, ScopeError},
};
use scraper::Html;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    error::Error,
    fmt,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    sync::watch,
    task::{Id, JoinSet},
    time::sleep,
};
use url::Url;

#[derive(Debug)]
pub enum CrawlInitError {
    Scope(ScopeError),
    Fetch(FetchError),
    InvalidRuntime(&'static str),
    InvalidCheckpoint(String),
}

impl fmt::Display for CrawlInitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scope(error) => write!(f, "{error}"),
            Self::Fetch(error) => write!(f, "{error}"),
            Self::InvalidRuntime(message) => write!(f, "invalid crawl runtime: {message}"),
            Self::InvalidCheckpoint(message) => write!(f, "invalid crawl checkpoint: {message}"),
        }
    }
}

impl Error for CrawlInitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Scope(error) => Some(error),
            Self::Fetch(error) => Some(error),
            Self::InvalidRuntime(_) | Self::InvalidCheckpoint(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CrawlRuntime {
    pub concurrency: usize,
    pub max_retries: u32,
    pub retry_backoff: Duration,
}

impl Default for CrawlRuntime {
    fn default() -> Self {
        Self {
            concurrency: 1,
            max_retries: 0,
            retry_backoff: Duration::from_millis(500),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    Exhausted,
    PageLimit,
    Cancelled,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CrawlSummary {
    pub scheduled: usize,
    pub attempted: usize,
    pub fetched: usize,
    pub failed: usize,
    #[serde(default)]
    pub skipped: usize,
    pub stop_reason: Option<StopReason>,
}

#[derive(Debug)]
pub enum CrawlEvent {
    Page {
        target: CrawlTarget,
        page: FetchedPage,
        parsed: Box<ParsedPage>,
    },
    Failure {
        target: CrawlTarget,
        error: String,
    },
    Skipped {
        target: CrawlTarget,
    },
}

enum TaskError {
    Failure(String),
    Skipped,
}

#[derive(Clone)]
pub struct CrawlCancellation(watch::Sender<bool>);

impl CrawlCancellation {
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    async fn cancelled(&self) {
        let mut receiver = self.0.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

/// Versioned crawl state. Store after persisting the corresponding output records.
#[derive(Debug, Serialize, Deserialize)]
pub struct CrawlCheckpoint {
    version: u32,
    scope: serde_json::Value,
    seeds: Vec<String>,
    seen: Vec<String>,
    #[serde(default)]
    final_urls: Vec<(String, u32)>,
    pending: Vec<CrawlTarget>,
    summary: CrawlSummary,
    limit_hit: bool,
}

/// Pull events to apply backpressure. With concurrency above one, completion
/// order can differ from discovery order.
pub struct Crawler {
    scope: CrawlScope,
    seeds: Vec<String>,
    fetcher: Arc<PolicyFetcher>,
    registry: CrawlRegistry,
    final_depths: HashMap<Url, u32>,
    queue: CrawlQueue,
    runtime: CrawlRuntime,
    tasks: JoinSet<Result<FetchedPage, TaskError>>,
    media_extensions: Option<Vec<String>>,
    in_flight: HashMap<Id, CrawlTarget>,
    cancellation: CrawlCancellation,
    summary: CrawlSummary,
    limit_hit: bool,
}

impl Crawler {
    pub fn new(
        seeds: &[Url],
        scope: CrawlScope,
        options: FetchOptions,
        delay: Duration,
    ) -> Result<Self, CrawlInitError> {
        Self::with_runtime(seeds, scope, options, delay, CrawlRuntime::default())
    }

    pub fn with_runtime(
        seeds: &[Url],
        scope: CrawlScope,
        options: FetchOptions,
        delay: Duration,
        runtime: CrawlRuntime,
    ) -> Result<Self, CrawlInitError> {
        Self::with_pacer(seeds, scope, options, RequestPacer::new(delay), runtime)
    }

    pub fn with_pacer(
        seeds: &[Url],
        scope: CrawlScope,
        options: FetchOptions,
        pacer: RequestPacer,
        runtime: CrawlRuntime,
    ) -> Result<Self, CrawlInitError> {
        if seeds.is_empty() {
            return Err(CrawlInitError::Scope(ScopeError::InvalidConfiguration(
                "seeds are required",
            )));
        }
        if !(1..=256).contains(&runtime.concurrency) || runtime.max_retries > 5 {
            return Err(CrawlInitError::InvalidRuntime(
                "concurrency must be 1–256 and retries 0–5",
            ));
        }
        let fetcher = Arc::new(
            PolicyFetcher::with_pacer(scope.clone(), options, pacer)
                .map_err(CrawlInitError::Fetch)?,
        );
        let mut registry = CrawlRegistry::default();
        let mut queue = CrawlQueue::new();
        let mut limit_hit = false;
        for seed in seeds {
            match registry.register(&scope, seed, 0) {
                Ok(url) => queue.enqueue(CrawlTarget {
                    url: url.to_string(),
                    depth: 0,
                    parent_url: None,
                }),
                Err(ScopeError::Duplicate) => {}
                Err(ScopeError::PageLimit) => limit_hit = true,
                Err(error) => return Err(CrawlInitError::Scope(error)),
            }
        }
        let (sender, _) = watch::channel(false);
        let summary = CrawlSummary {
            scheduled: registry.len(),
            ..CrawlSummary::default()
        };
        Ok(Self {
            scope,
            seeds: seeds.iter().map(ToString::to_string).collect(),
            fetcher,
            registry,
            final_depths: HashMap::new(),
            queue,
            runtime,
            tasks: JoinSet::new(),
            media_extensions: None,
            in_flight: HashMap::new(),
            cancellation: CrawlCancellation(sender),
            summary,
            limit_hit,
        })
    }

    pub fn cancellation_handle(&self) -> CrawlCancellation {
        self.cancellation.clone()
    }

    /// Avoid scheduling discovered media as pages and skip non-HTML responses.
    pub fn set_media_mode(&mut self, document_extensions: Vec<String>) {
        self.media_extensions = Some(document_extensions);
    }
    pub fn summary(&self) -> &CrawlSummary {
        &self.summary
    }

    async fn stop_cancelled(&mut self) {
        self.tasks.abort_all();
        while self.tasks.join_next().await.is_some() {}
        let mut pending: Vec<_> = self.in_flight.drain().map(|(_, target)| target).collect();
        pending.sort_by(|a, b| (a.depth, &a.url).cmp(&(b.depth, &b.url)));
        for target in pending {
            self.queue.enqueue(target);
        }
        self.summary.attempted = self.summary.fetched + self.summary.failed + self.summary.skipped;
        self.summary.stop_reason = Some(StopReason::Cancelled);
    }

    /// Snapshot pending work. In-flight requests are replayed after restoration.
    pub fn checkpoint(&self) -> CrawlCheckpoint {
        let mut pending: Vec<_> = self.in_flight.values().cloned().collect();
        pending.sort_by(|a, b| (a.depth, &a.url).cmp(&(b.depth, &b.url)));
        pending.extend(self.queue.iter().cloned());
        let mut summary = self.summary.clone();
        summary.attempted = summary.fetched + summary.failed + summary.skipped;
        summary.stop_reason = None;
        let mut final_urls: Vec<_> = self
            .final_depths
            .iter()
            .map(|(url, depth)| (url.to_string(), *depth))
            .collect();
        final_urls.sort();
        CrawlCheckpoint {
            version: 2,
            scope: serde_json::to_value(&self.scope).expect("scope is serializable"),
            seeds: self.seeds.clone(),
            seen: self
                .registry
                .urls()
                .iter()
                .map(ToString::to_string)
                .collect(),
            final_urls,
            pending,
            summary,
            limit_hit: self.limit_hit,
        }
    }

    /// Restore a checkpoint against the same seeds and scope. Revalidates all URLs.
    pub fn resume(
        checkpoint: CrawlCheckpoint,
        seeds: &[Url],
        scope: CrawlScope,
        options: FetchOptions,
        delay: Duration,
        runtime: CrawlRuntime,
    ) -> Result<Self, CrawlInitError> {
        let invalid = |reason: &str| CrawlInitError::InvalidCheckpoint(reason.to_owned());
        if checkpoint.version != 2
            || checkpoint.scope
                != serde_json::to_value(&scope).map_err(|_| invalid("scope encoding"))?
            || checkpoint.seeds != seeds.iter().map(ToString::to_string).collect::<Vec<_>>()
        {
            return Err(invalid("version, seeds or scope differ"));
        }
        let mut crawler = Self::with_runtime(seeds, scope, options, delay, runtime)?;
        let mut registry = CrawlRegistry::default();
        for value in checkpoint.seen {
            let url = Url::parse(&value).map_err(|_| invalid("invalid registered URL"))?;
            registry
                .register(&crawler.scope, &url, 0)
                .map_err(|_| invalid("invalid or duplicate registered URL"))?;
        }
        let mut queue = CrawlQueue::new();
        let mut final_depths = HashMap::new();
        for (value, depth) in checkpoint.final_urls {
            let url = Url::parse(&value).map_err(|_| invalid("invalid final URL"))?;
            crawler
                .scope
                .check(&url, depth)
                .map_err(|_| invalid("final URL outside scope"))?;
            let normalized = super::scope::normalize_url(&url);
            if normalized.as_str() != value || final_depths.insert(normalized, depth).is_some() {
                return Err(invalid("duplicate or noncanonical final URL"));
            }
        }
        let mut queued = std::collections::HashSet::new();
        for target in checkpoint.pending {
            let url = Url::parse(&target.url).map_err(|_| invalid("invalid pending URL"))?;
            crawler
                .scope
                .check(&url, target.depth)
                .map_err(|_| invalid("pending URL outside scope"))?;
            if !registry.contains(&url) || !queued.insert(url) {
                return Err(invalid("unregistered or duplicate pending URL"));
            }
            queue.enqueue(target);
        }
        if checkpoint.summary.fetched != final_depths.len()
            || checkpoint.summary.scheduled != registry.len()
            || checkpoint
                .summary
                .fetched
                .checked_add(checkpoint.summary.failed)
                .and_then(|count| count.checked_add(checkpoint.summary.skipped))
                != Some(checkpoint.summary.attempted)
            || checkpoint.summary.attempted.checked_add(queued.len()) != Some(registry.len())
        {
            return Err(invalid("inconsistent counters"));
        }
        crawler.registry = registry;
        crawler.final_depths = final_depths;
        crawler.queue = queue;
        crawler.summary = checkpoint.summary;
        crawler.summary.stop_reason = None;
        crawler.limit_hit = checkpoint.limit_hit;
        Ok(crawler)
    }

    fn dispatch(&mut self) {
        while self.tasks.len() < self.runtime.concurrency {
            let Some(target) = self.queue.take_next() else {
                break;
            };
            let url = Url::parse(&target.url).expect("registered URL");
            let depth = target.depth;
            let fetcher = self.fetcher.clone();
            let runtime = self.runtime;
            let media_mode = self.media_extensions.is_some();
            let task = self.tasks.spawn(async move {
                for retry in 0..=runtime.max_retries {
                    match fetcher.fetch(&url, depth).await {
                        Ok(page) => return Ok(page),
                        Err(error) if retry < runtime.max_retries && transient(&error) => {
                            let Some(delay) = retry_delay(
                                &error,
                                runtime.retry_backoff,
                                retry,
                                SystemTime::now(),
                            ) else {
                                return Err(TaskError::Failure(error.to_string()));
                            };
                            sleep(delay).await;
                        }
                        Err(PolicyError::Fetch(FetchError::UnsupportedContentType(_)))
                            if media_mode =>
                        {
                            return Err(TaskError::Skipped);
                        }
                        Err(error) => return Err(TaskError::Failure(error.to_string())),
                    }
                }
                unreachable!("retry loop always returns")
            });
            self.in_flight.insert(task.id(), target);
            self.summary.attempted += 1;
        }
    }

    pub async fn next_event(&mut self) -> Option<CrawlEvent> {
        self.next_event_with(|_, _| ())
            .await
            .map(|(event, _)| event)
    }

    /// Process a successful page using its already parsed HTML. Failures have no
    /// processing result. The callback runs synchronously before the event returns.
    pub async fn next_event_with<T>(
        &mut self,
        process: impl FnOnce(&FetchedPage, &Html) -> T,
    ) -> Option<(CrawlEvent, Option<T>)> {
        if self.summary.stop_reason.is_some() {
            return None;
        }
        if !*self.cancellation.0.borrow() {
            self.dispatch();
        }
        if *self.cancellation.0.borrow() {
            self.stop_cancelled().await;
            return None;
        }
        if self.tasks.is_empty() {
            self.summary.stop_reason = Some(if self.limit_hit {
                StopReason::PageLimit
            } else {
                StopReason::Exhausted
            });
            return None;
        }
        let completed = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => {
                self.stop_cancelled().await;
                return None;
            }
            result = self.tasks.join_next_with_id() => result.expect("nonempty task set"),
        };
        let (id, result) = match completed {
            Ok((id, result)) => (id, result),
            Err(error) => (
                error.id(),
                Err(TaskError::Failure(format!("crawl task failed: {error}"))),
            ),
        };
        let target = self.in_flight.remove(&id).expect("tracked task");
        let page = match result {
            Ok(page) => page,
            Err(TaskError::Skipped) => {
                self.summary.skipped += 1;
                return Some((CrawlEvent::Skipped { target }, None));
            }
            Err(TaskError::Failure(error)) => {
                self.summary.failed += 1;
                return Some((CrawlEvent::Failure { target, error }, None));
            }
        };
        let final_url = super::scope::normalize_url(
            &Url::parse(&page.final_address).expect("validated response URL"),
        );
        let duplicate = self.final_depths.contains_key(&final_url);
        if self
            .final_depths
            .get(&final_url)
            .is_some_and(|depth| *depth <= target.depth)
        {
            self.summary.skipped += 1;
            return Some((CrawlEvent::Skipped { target }, None));
        }
        let document = Html::parse_document(&page.body);
        let parsed = match parse_document(&document, &page.final_address) {
            Ok(parsed) => parsed,
            Err(error) => {
                self.summary.failed += 1;
                return Some((
                    CrawlEvent::Failure {
                        target,
                        error: error.to_string(),
                    },
                    None,
                ));
            }
        };
        self.final_depths.insert(final_url, target.depth);
        if duplicate {
            self.summary.skipped += 1;
        } else {
            self.summary.fetched += 1;
        }
        let media_urls: std::collections::HashSet<_> = self
            .media_extensions
            .as_ref()
            .map(|extensions| {
                discover_media(
                    &document,
                    &parsed.base_url,
                    &parsed.document_url,
                    extensions,
                )
                .into_iter()
                .map(|item| super::scope::normalize_url(&item.url))
                .collect()
            })
            .unwrap_or_default();
        if let Some(depth) = target.depth.checked_add(1) {
            for link in &parsed.links {
                if media_urls.contains(&super::scope::normalize_url(link)) {
                    continue;
                }
                match self.registry.register(&self.scope, link, depth) {
                    Ok(url) => self.queue.enqueue(CrawlTarget {
                        url: url.to_string(),
                        depth,
                        parent_url: Some(page.final_address.clone()),
                    }),
                    Err(ScopeError::PageLimit) => self.limit_hit = true,
                    Err(_) => {}
                }
            }
        }
        self.summary.scheduled = self.registry.len();
        // A later, shallower route can discover links beyond the earlier depth.
        if duplicate {
            return Some((CrawlEvent::Skipped { target }, None));
        }
        let output = process(&page, &document);
        Some((
            CrawlEvent::Page {
                target,
                page,
                parsed: Box::new(parsed),
            },
            Some(output),
        ))
    }
}

fn transient(error: &PolicyError) -> bool {
    match error {
        PolicyError::Fetch(FetchError::Status {
            status: 429 | 500 | 502 | 503 | 504,
            ..
        }) => true,
        PolicyError::Fetch(FetchError::Http(error)) => error.is_timeout() || error.is_connect(),
        _ => false,
    }
}

const MAX_RETRY_WAIT: Duration = Duration::from_secs(30);

fn retry_delay(
    error: &PolicyError,
    backoff: Duration,
    retry: u32,
    now: SystemTime,
) -> Option<Duration> {
    let base = backoff
        .saturating_mul(1u32.checked_shl(retry).unwrap_or(u32::MAX))
        .min(MAX_RETRY_WAIT);
    let server = match error {
        PolicyError::Fetch(FetchError::Status {
            retry_after: Some(value),
            ..
        }) => value.delay_at(now),
        _ => Duration::ZERO,
    };
    let delay = base.max(server);
    (delay <= MAX_RETRY_WAIT).then_some(delay)
}

#[cfg(test)]
mod retry_tests {
    use super::super::fetcher::RetryAfter;
    use super::*;
    use std::time::UNIX_EPOCH;

    #[test]
    fn respects_server_dates_and_wait_budget() {
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let error = |retry_after| {
            PolicyError::Fetch(FetchError::Status {
                url: "https://example.org/".into(),
                status: 503,
                retry_after,
            })
        };
        let date = httpdate::fmt_http_date(now + Duration::from_secs(12));
        assert_eq!(
            RetryAfter::parse(&date).unwrap().delay_at(now),
            Duration::from_secs(12)
        );
        assert_eq!(
            retry_delay(
                &error(RetryAfter::parse("12")),
                Duration::from_secs(1),
                1,
                now
            ),
            Some(Duration::from_secs(12))
        );
        assert_eq!(
            retry_delay(
                &error(RetryAfter::parse(&date)),
                Duration::from_secs(1),
                1,
                now
            ),
            Some(Duration::from_secs(12))
        );
        assert_eq!(RetryAfter::parse("garbage"), None);
        assert_eq!(
            retry_delay(
                &error(RetryAfter::parse("garbage")),
                Duration::from_secs(1),
                1,
                now
            ),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            retry_delay(
                &error(RetryAfter::parse("31")),
                Duration::from_secs(1),
                0,
                now
            ),
            None
        );
        assert_eq!(
            retry_delay(
                &error(RetryAfter::parse("9999999999999999999999999")),
                Duration::ZERO,
                0,
                now
            ),
            None
        );
        assert_eq!(RetryAfter::Date(UNIX_EPOCH).delay_at(now), Duration::ZERO);
    }
}
