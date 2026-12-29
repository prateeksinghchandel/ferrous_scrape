//! Typed YAML configuration and validation for the shared library and CLI.

use crate::{
    crawler::{
        fetcher::FetchOptions,
        scope::{CrawlScope, DestinationPolicy},
    },
    exporter::OutputFormat,
    extractor::ExtractionConfig,
    processor::normalize::ProcessingOptions,
};
use serde::{Deserialize, Serialize};
use std::{error::Error, fmt, io::Read, time::Duration};
use url::Url;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub start_urls: Vec<String>,
    pub scope: ScopeConfig,
    pub crawler: CrawlerConfig,
    pub extraction: ExtractionConfig,
    pub processing: ProcessingOptions,
    pub output: OutputConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScopeConfig {
    pub allowed_paths: Vec<String>,
    /// Additional trusted origins for redirects and subsequent link discovery.
    pub allowed_redirect_origins: Vec<String>,
    pub max_depth: u32,
    pub max_pages: usize,
    /// Enable only for trusted local or private sites.
    pub allow_private: bool,
}

impl Default for ScopeConfig {
    fn default() -> Self {
        Self {
            allowed_paths: Vec::new(),
            allowed_redirect_origins: Vec::new(),
            max_depth: 2,
            max_pages: 100,
            allow_private: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CrawlerConfig {
    pub timeout_secs: u64,
    pub user_agent: String,
    pub max_body_bytes: usize,
    pub delay_ms: u64,
    pub concurrency: usize,
    pub max_retries: u32,
    pub retry_backoff_ms: u64,
}

impl Default for CrawlerConfig {
    fn default() -> Self {
        let fetch = FetchOptions::default();
        Self {
            timeout_secs: fetch.timeout.as_secs(),
            user_agent: fetch.user_agent,
            max_body_bytes: fetch.max_body_bytes,
            delay_ms: 500,
            concurrency: 1,
            max_retries: 0,
            retry_backoff_ms: 500,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OutputConfig {
    pub format: OutputFormat,
    /// None or "-" writes to stdout.
    pub path: Option<String>,
    /// Field names for CSV, in output order.
    pub columns: Vec<String>,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            format: OutputFormat::Ndjson,
            path: None,
            columns: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub struct ConfigError(pub String);
impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl Error for ConfigError {}

pub struct ValidatedConfig {
    pub seeds: Vec<Url>,
    pub scope: CrawlScope,
    pub fetch: FetchOptions,
    pub delay: Duration,
    pub runtime: crate::crawler::crawl::CrawlRuntime,
}

impl AppConfig {
    pub fn from_yaml(reader: impl Read) -> Result<Self, ConfigError> {
        serde_yaml::from_reader(reader)
            .map_err(|error| ConfigError(format!("invalid YAML configuration: {error}")))
    }

    pub fn validate(&self) -> Result<ValidatedConfig, ConfigError> {
        if self.start_urls.is_empty() {
            return Err(ConfigError("at least one start URL is required".into()));
        }
        if self.crawler.timeout_secs == 0 || self.crawler.max_body_bytes == 0 {
            return Err(ConfigError(
                "timeout and body limit must be positive".into(),
            ));
        }
        if !(1..=256).contains(&self.crawler.concurrency) || self.crawler.max_retries > 5 {
            return Err(ConfigError(
                "concurrency must be 1–256 and retries 0–5".into(),
            ));
        }
        let seeds = self
            .start_urls
            .iter()
            .map(|url| {
                Url::parse(url)
                    .map_err(|error| ConfigError(format!("invalid start URL {url}: {error}")))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let destination = if self.scope.allow_private {
            DestinationPolicy::AllowPrivate
        } else {
            DestinationPolicy::PublicOnly
        };
        let scope = CrawlScope::new(
            &seeds,
            self.scope.allowed_paths.clone(),
            self.scope.max_depth,
            self.scope.max_pages,
            destination,
        )
        .and_then(|scope| scope.with_redirect_origins(self.scope.allowed_redirect_origins.clone()))
        .map_err(|error| ConfigError(error.to_string()))?;
        Ok(ValidatedConfig {
            seeds,
            scope,
            fetch: FetchOptions {
                timeout: Duration::from_secs(self.crawler.timeout_secs),
                user_agent: self.crawler.user_agent.clone(),
                max_body_bytes: self.crawler.max_body_bytes,
            },
            delay: Duration::from_millis(self.crawler.delay_ms),
            runtime: crate::crawler::crawl::CrawlRuntime {
                concurrency: self.crawler.concurrency,
                max_retries: self.crawler.max_retries,
                retry_backoff: Duration::from_millis(self.crawler.retry_backoff_ms),
            },
        })
    }
}
