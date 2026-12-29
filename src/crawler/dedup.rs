//! Register eligible targets once before adding them to the crawl queue.

use super::scope::{CrawlScope, ScopeError, normalize_url};
use std::collections::HashSet;
use url::Url;

#[derive(Debug, Default)]
pub struct CrawlRegistry {
    seen: HashSet<Url>,
}

impl CrawlRegistry {
    /// The page limit counts distinct scheduled targets, including failed attempts.
    pub fn register(
        &mut self,
        scope: &CrawlScope,
        url: &Url,
        depth: u32,
    ) -> Result<Url, ScopeError> {
        scope.check(url, depth)?;
        let url = normalize_url(url);
        if self.seen.contains(&url) {
            return Err(ScopeError::Duplicate);
        }
        if self.seen.len() >= scope.max_pages() {
            return Err(ScopeError::PageLimit);
        }
        self.seen.insert(url.clone());
        Ok(url)
    }

    pub fn urls(&self) -> Vec<Url> {
        let mut urls: Vec<_> = self.seen.iter().cloned().collect();
        urls.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        urls
    }

    pub fn contains(&self, url: &Url) -> bool {
        self.seen.contains(url)
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}
