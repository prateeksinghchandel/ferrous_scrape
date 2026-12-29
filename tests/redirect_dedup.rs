use ferrous_scrape::crawler::{
    crawl::{CrawlEvent, CrawlRuntime, Crawler},
    fetcher::FetchOptions,
    scope::{CrawlScope, DestinationPolicy},
};
use std::{collections::HashSet, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

async fn fixture(depth_case: bool) -> (Url, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut bytes = [0; 2048];
                let n = stream.read(&mut bytes).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&bytes[..n]);
                let path = request.split_whitespace().nth(1).unwrap_or("/");
                let (status, headers, body) = match path {
                    "/robots.txt" => ("404 Not Found", "", ""),
                    "/" if depth_case => {
                        ("200 OK", "", "<a href='/slow'>S</a><a href='/branch'>B</a>")
                    }
                    "/" => (
                        "200 OK",
                        "",
                        "<a href='/redirect'>R</a><a href='/next'>N</a><a href='/next?q=1'>Q</a>",
                    ),
                    "/redirect" => ("302 Found", "Location: /next\r\n", ""),
                    "/next" | "/next?q=1" => ("200 OK", "", "next"),
                    "/slow" => {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        ("302 Found", "Location: /shared\r\n", "")
                    }
                    "/branch" => ("200 OK", "", "<a href='/via'>V</a>"),
                    "/via" => ("302 Found", "Location: /shared\r\n", ""),
                    "/shared" => ("200 OK", "", "<a href='/child'>C</a>"),
                    "/child" => ("200 OK", "", "child"),
                    _ => ("404 Not Found", "", ""),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\n{headers}Content-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            });
        }
    });
    (base, server)
}

fn scope(base: &Url) -> CrawlScope {
    CrawlScope::new(
        std::slice::from_ref(base),
        vec![],
        2,
        20,
        DestinationPolicy::AllowPrivate,
    )
    .unwrap()
}

#[tokio::test]
async fn redirects_are_deduplicated_across_resume_and_queries_remain_distinct() {
    let (base, server) = fixture(false).await;
    let seeds = std::slice::from_ref(&base);
    let mut crawler =
        Crawler::new(seeds, scope(&base), FetchOptions::default(), Duration::ZERO).unwrap();
    let mut urls = HashSet::new();
    for _ in 0..2 {
        let Some(CrawlEvent::Page { page, .. }) = crawler.next_event().await else {
            panic!("expected page")
        };
        assert!(urls.insert(page.final_address));
    }
    let bytes = serde_json::to_vec(&crawler.checkpoint()).unwrap();
    drop(crawler);
    let mut crawler = Crawler::resume(
        serde_json::from_slice(&bytes).unwrap(),
        seeds,
        scope(&base),
        FetchOptions::default(),
        Duration::ZERO,
        CrawlRuntime::default(),
    )
    .unwrap();
    while let Some(event) = crawler.next_event().await {
        match event {
            CrawlEvent::Page { page, .. } => assert!(urls.insert(page.final_address)),
            CrawlEvent::Skipped { .. } => {}
            CrawlEvent::Failure { error, .. } => panic!("{error}"),
        }
    }
    assert_eq!(urls.len(), 3);
    assert!(urls.contains(base.join("next").unwrap().as_str()));
    assert!(urls.contains(base.join("next?q=1").unwrap().as_str()));
    assert_eq!(crawler.summary().skipped, 1);
    server.abort();
}

#[tokio::test]
async fn shallower_duplicate_still_discovers_children() {
    let (base, server) = fixture(true).await;
    let mut crawler = Crawler::with_runtime(
        std::slice::from_ref(&base),
        scope(&base),
        FetchOptions::default(),
        Duration::ZERO,
        CrawlRuntime {
            concurrency: 3,
            ..CrawlRuntime::default()
        },
    )
    .unwrap();
    let mut urls = HashSet::new();
    while let Some(event) = crawler.next_event().await {
        match event {
            CrawlEvent::Page { page, .. } => assert!(urls.insert(page.final_address)),
            CrawlEvent::Skipped { .. } => {}
            CrawlEvent::Failure { error, .. } => panic!("{error}"),
        }
    }
    assert!(urls.contains(base.join("shared").unwrap().as_str()));
    assert!(urls.contains(base.join("child").unwrap().as_str()));
    assert_eq!(crawler.summary().skipped, 1);
    server.abort();
}

#[tokio::test]
async fn cli_summary_accounts_for_redirect_duplicates() {
    let (base, server) = fixture(false).await;
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
            .args([
                "scrape",
                "--url",
                base.as_str(),
                "--allow-private",
                "--max-depth",
                "1",
            ])
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap().lines().count(), 3);
    assert!(String::from_utf8_lossy(&output.stderr).contains("skipped=1"));
    server.abort();
}
