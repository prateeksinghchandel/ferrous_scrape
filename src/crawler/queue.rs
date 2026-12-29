use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// A URL waiting to be crawled.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawlTarget {
    pub url: String,
    pub depth: u32,
    pub parent_url: Option<String>,
}

/// A first-in, first-out queue of crawl targets.
#[derive(Debug, Default)]
pub struct CrawlQueue {
    pending: VecDeque<CrawlTarget>,
}

impl CrawlQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn enqueue(&mut self, target: CrawlTarget) {
        self.pending.push_back(target);
    }

    pub fn iter(&self) -> impl Iterator<Item = &CrawlTarget> {
        self.pending.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn take_next(&mut self) -> Option<CrawlTarget> {
        self.pending.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::{CrawlQueue, CrawlTarget};

    #[test]
    fn targets_are_returned_in_insertion_order() {
        let mut queue = CrawlQueue::new();
        assert!(queue.is_empty());
        for url in ["https://example.com/", "https://example.com/next"] {
            queue.enqueue(CrawlTarget {
                url: url.to_owned(),
                depth: 0,
                parent_url: None,
            });
        }
        assert_eq!(queue.take_next().unwrap().url, "https://example.com/");
        assert_eq!(queue.take_next().unwrap().url, "https://example.com/next");
        assert!(queue.is_empty());
        assert!(queue.take_next().is_none());
    }
}
