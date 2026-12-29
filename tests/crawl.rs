mod common;

use ferrous_scrape::crawler::{
    crawl::{CrawlEvent, Crawler, StopReason},
    fetcher::FetchOptions,
    scope::{CrawlScope, DestinationPolicy},
};
use std::time::Duration;
use url::Url;

fn crawler(seed: &Url, depth: u32, pages: usize) -> Crawler {
    let scope = CrawlScope::new(
        std::slice::from_ref(seed),
        vec![],
        depth,
        pages,
        DestinationPolicy::AllowPrivate,
    )
    .unwrap();
    Crawler::new(
        std::slice::from_ref(seed),
        scope,
        FetchOptions::default(),
        Duration::ZERO,
    )
    .unwrap()
}

#[tokio::test]
async fn crawls_in_order_and_continues_after_failure() {
    let site = common::linked_site();
    let mut crawler = crawler(&site.base, 2, 10);
    let mut events = Vec::new();
    while let Some(event) = crawler.next_event().await {
        match event {
            CrawlEvent::Page { target, .. } => events.push((target.url, true)),
            CrawlEvent::Failure { target, .. } => events.push((target.url, false)),
            CrawlEvent::Skipped { .. } => panic!("ordinary crawl must not skip resources"),
        }
    }
    assert_eq!(events.len(), 5);
    assert_eq!(events[0], (site.base.to_string(), true));
    assert_eq!(events[1], (site.base.join("a").unwrap().to_string(), true));
    assert!(!events[2].1);
    assert!(!events[3].1);
    assert!(events[4].1);
    let summary = crawler.summary();
    assert_eq!(
        (
            summary.scheduled,
            summary.attempted,
            summary.fetched,
            summary.failed
        ),
        (5, 5, 3, 2)
    );
    assert_eq!(summary.stop_reason, Some(StopReason::Exhausted));
    assert_eq!(
        site.requests(),
        ["/robots.txt", "/", "/a", "/missing", "/b"]
    );
}

#[tokio::test]
async fn limits_depth_pages_and_cancellation() {
    let site = common::linked_site();
    let mut limited = crawler(&site.base, 0, 1);
    while limited.next_event().await.is_some() {}
    assert_eq!(limited.summary().attempted, 1);
    assert_eq!(limited.summary().stop_reason, Some(StopReason::Exhausted));

    let mut limited = crawler(&site.base, 2, 1);
    while limited.next_event().await.is_some() {}
    assert_eq!(limited.summary().stop_reason, Some(StopReason::PageLimit));

    let mut cancelled = crawler(&site.base, 2, 10);
    cancelled.cancellation_handle().cancel();
    assert!(cancelled.next_event().await.is_none());
    assert_eq!(cancelled.summary().attempted, 0);
    assert_eq!(cancelled.summary().stop_reason, Some(StopReason::Cancelled));
}
