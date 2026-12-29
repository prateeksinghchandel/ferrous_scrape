//! Bounded retrieval interface for application and tool adapters.

use crate::{
    crawler::{
        crawl::{CrawlEvent, CrawlRuntime, CrawlSummary, Crawler},
        fetcher::FetchOptions,
        scope::{CrawlScope, DestinationPolicy},
    },
    extractor::{ExtractionConfig, Extractor, FieldSelector, PageRecord},
};
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, error::Error, fmt, io, sync::LazyLock, time::Duration};
use tokio::time::{Instant, timeout_at};
use url::Url;

pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_REDIRECT_ORIGINS: usize = 8;
const MAX_TEXT_CHARS: usize = 12_000;
const MAX_RECORD_BYTES: usize = 900 * 1024;
static READABLE_ROOTS: LazyLock<[Selector; 3]> = LazyLock::new(|| {
    ["main", "article", "body"].map(|selector| Selector::parse(selector).unwrap())
});

#[derive(Default)]
struct ByteCount(usize);

impl io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalRequest {
    pub url: String,
    #[serde(default)]
    pub redirect_origins: Vec<String>,
    #[serde(default)]
    pub max_depth: u32,
    #[serde(default = "one")]
    pub max_pages: usize,
    #[serde(default)]
    pub selectors: BTreeMap<String, FieldSelector>,
}

fn one() -> usize {
    1
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RetrievalFailure {
    pub url: String,
    pub error: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RetrievalResponse {
    pub records: Vec<PageRecord>,
    pub failures: Vec<RetrievalFailure>,
    pub summary: CrawlSummary,
    /// The time or output budget was reached, or readable text was shortened.
    pub truncated: bool,
}

#[derive(Debug)]
pub struct RetrievalError(pub String);
impl fmt::Display for RetrievalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl Error for RetrievalError {}

/// Retrieve public websites under fixed time, page and response budgets.
/// Website content is untrusted and should be treated as data by callers.
pub async fn retrieve(request: RetrievalRequest) -> Result<RetrievalResponse, RetrievalError> {
    retrieve_with_policy(request, DestinationPolicy::PublicOnly).await
}

async fn retrieve_with_policy(
    request: RetrievalRequest,
    destination: DestinationPolicy,
) -> Result<RetrievalResponse, RetrievalError> {
    let invalid = |message: &str| RetrievalError(message.to_owned());
    if request.redirect_origins.len() > MAX_REDIRECT_ORIGINS
        || request
            .redirect_origins
            .iter()
            .any(|origin| origin.len() > 2048)
        || request.url.len() > 2048
        || request.max_depth > 2
        || !(1..=20).contains(&request.max_pages)
        || request.selectors.len() > 16
        || request.selectors.iter().any(|(name, field)| {
            name.len() > 64
                || field.selector.len() > 256
                || field.attribute.as_ref().is_some_and(|a| a.len() > 64)
        })
    {
        return Err(invalid("retrieval limits exceeded"));
    }
    let seed = Url::parse(&request.url).map_err(|e| RetrievalError(e.to_string()))?;
    let seeds = std::slice::from_ref(&seed);
    let scope = CrawlScope::new(
        seeds,
        vec![],
        request.max_depth,
        request.max_pages,
        destination,
    )
    .and_then(|scope| scope.with_redirect_origins(request.redirect_origins))
    .map_err(|e| RetrievalError(e.to_string()))?;
    let extractor = Extractor::new(&ExtractionConfig {
        automatic: false,
        selectors: request.selectors,
    })
    .map_err(|e| RetrievalError(e.to_string()))?;
    let fetch = FetchOptions {
        timeout: Duration::from_secs(10),
        max_body_bytes: 512 * 1024,
        ..FetchOptions::default()
    };
    let mut crawler = Crawler::with_runtime(
        seeds,
        scope,
        fetch,
        Duration::from_millis(250),
        CrawlRuntime {
            concurrency: 2,
            ..CrawlRuntime::default()
        },
    )
    .map_err(|e| RetrievalError(e.to_string()))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut records = Vec::new();
    let mut failures = Vec::new();
    let mut bytes = 0usize;
    let mut truncated = false;
    loop {
        let event = match timeout_at(
            deadline,
            crawler.next_event_with(|page, document| {
                let record = extractor.extract_document(document, &page.final_address);
                let (text, shortened) = readable_document(document);
                (record, text, shortened)
            }),
        )
        .await
        {
            Ok(Some(event)) => event,
            Ok(None) => break,
            Err(_) => {
                truncated = true;
                crawler.cancellation_handle().cancel();
                let _ = crawler.next_event().await;
                break;
            }
        };
        match event {
            (CrawlEvent::Page { .. }, result) => {
                let (mut record, text, shortened) = result.expect("successful pages are processed");
                truncated |= shortened;
                record
                    .fields
                    .entry("text".into())
                    .or_insert_with(|| serde_json::Value::String(text));
                let mut size = ByteCount::default();
                serde_json::to_writer(&mut size, &record)
                    .map_err(|e| RetrievalError(e.to_string()))?;
                let size = size.0;
                if size > MAX_RECORD_BYTES.saturating_sub(bytes) {
                    truncated = true;
                    crawler.cancellation_handle().cancel();
                    let _ = crawler.next_event().await;
                    break;
                }
                bytes += size;
                records.push(record);
            }
            (CrawlEvent::Failure { target, error }, _) => failures.push(RetrievalFailure {
                url: target.url,
                error,
            }),
            (CrawlEvent::Skipped { .. }, _) => {}
        }
    }
    Ok(RetrievalResponse {
        records,
        failures,
        summary: crawler.summary().clone(),
        truncated,
    })
}

#[cfg(test)]
fn readable_text(html: &str) -> (String, bool) {
    readable_document(&Html::parse_document(html))
}

fn readable_document(document: &Html) -> (String, bool) {
    let root = READABLE_ROOTS
        .iter()
        .find_map(|selector| document.select(selector).next());
    let Some(root) = root else {
        return (String::new(), false);
    };
    let mut text = String::new();
    let mut count = 0;
    for node in root.descendants() {
        let Some(value) = node.value().as_text() else {
            continue;
        };
        if node
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|element| {
                matches!(
                    element.value().name(),
                    "script" | "style" | "noscript" | "template"
                ) || element.attr("hidden").is_some()
            })
        {
            continue;
        }
        for word in value.split_whitespace() {
            if !text.is_empty() {
                if count >= MAX_TEXT_CHARS {
                    return (text, true);
                }
                text.push(' ');
                count += 1;
            }
            for character in word.chars() {
                if count >= MAX_TEXT_CHARS {
                    return (text, true);
                }
                text.push(character);
                count += 1;
            }
        }
    }
    (text, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readable_text_ignores_scripts_and_hidden_nodes() {
        let (text, truncated) = readable_text(
            "<body><nav>Menu</nav><main>Hello <b>world</b><script>secret()</script><span hidden>hidden</span></main></body>",
        );
        assert_eq!(text, "Hello world");
        assert!(!truncated);
    }

    #[tokio::test]
    async fn retrieves_structured_text_from_a_trusted_fixture() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 2048];
                let count = stream.read(&mut bytes).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&bytes[..count]);
                let path = request.split_whitespace().nth(1).unwrap_or("/");
                let (status, body) = match path {
                    "/robots.txt" => ("404 Not Found", ""),
                    "/" => (
                        "200 OK",
                        "<title>Home</title><main>Hello <b>world</b><a href='/next'>Next</a></main>",
                    ),
                    _ => ("200 OK", "<title>Next</title><main>Second page</main>"),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        let result = retrieve_with_policy(
            RetrievalRequest {
                url: base,
                redirect_origins: vec![],
                max_depth: 1,
                max_pages: 2,
                selectors: BTreeMap::new(),
            },
            DestinationPolicy::AllowPrivate,
        )
        .await
        .unwrap();
        server.abort();
        assert_eq!(result.records.len(), 2);
        assert_eq!(result.records[0].fields["text"], "Hello world Next");
        assert!(result.failures.is_empty());
    }

    #[tokio::test]
    async fn redirects_require_explicit_origin() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", target.local_addr().unwrap());
        let destination = origin.clone();
        let target_task = tokio::spawn(async move {
            loop {
                let (mut stream, _) = target.accept().await.unwrap();
                let mut buf = [0; 2048];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nDone",
                    )
                    .await;
            }
        });
        let seed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", seed.local_addr().unwrap());
        let seed_task = tokio::spawn(async move {
            loop {
                let (mut stream, _) = seed.accept().await.unwrap();
                let mut buf = [0; 2048];
                let n = stream.read(&mut buf).await.unwrap();
                let request = String::from_utf8_lossy(&buf[..n]);
                let response = if request.starts_with("GET /robots.txt ") {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_owned()
                } else {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: {destination}/page\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                };
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        let request = |redirect_origins| RetrievalRequest {
            url: url.clone(),
            redirect_origins,
            max_depth: 0,
            max_pages: 1,
            selectors: BTreeMap::new(),
        };
        let denied = retrieve_with_policy(request(vec![]), DestinationPolicy::AllowPrivate)
            .await
            .unwrap();
        assert_eq!(denied.failures.len(), 1);
        let allowed = retrieve_with_policy(
            request(vec![origin.clone()]),
            DestinationPolicy::AllowPrivate,
        )
        .await
        .unwrap();
        assert_eq!(allowed.records.len(), 1);
        assert!(allowed.failures.is_empty());
        assert!(retrieve(request(vec![origin])).await.is_err());
        seed_task.abort();
        target_task.abort();
    }

    #[tokio::test]
    async fn rejects_private_urls_and_excess_budgets() {
        let request = |url: &str, pages| RetrievalRequest {
            url: url.into(),
            redirect_origins: vec![],
            max_depth: 0,
            max_pages: pages,
            selectors: BTreeMap::new(),
        };
        assert!(retrieve(request("http://127.0.0.1/", 1)).await.is_err());
        assert!(retrieve(request("https://example.com/", 21)).await.is_err());
    }
}
