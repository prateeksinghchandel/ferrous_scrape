# Rust library

Extract records from supplied HTML without network access

```rust
use ferrous_scrape::extractor::{ExtractionConfig, Extractor};

let extractor = Extractor::new(&ExtractionConfig::default()).expect("valid selectors");
let record = extractor.extract(
    "<title>Example</title><h1>Welcome</h1>",
    "https://example.com/",
);
assert_eq!(record.title.as_deref(), Some("Example"));
```

For a live crawl, construct a `CrawlScope` from seed URLs and a destination policy, then create a `Crawler`. Call `next_event().await` until it returns `None`. Events contain a fetched page, a failure or a skipped target. Read `summary()` for counts and the stop reason. A cancellation handle can stop an in-flight crawl.

Use `DestinationPolicy::PublicOnly` for untrusted input. The guarded crawler applies scope and robots checks. The low-level `PageFetcher` does not apply these policies.
