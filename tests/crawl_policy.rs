use ferrous_scrape::crawler::{
    fetcher::FetchOptions,
    policy::{PolicyError, PolicyFetcher},
    scope::{CrawlScope, DestinationPolicy, ScopeError},
};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use url::Url;

// Serve exactly the expected requests. A deadline prevents a failed assertion
// from leaving a fixture worker waiting indefinitely.
fn site(expected: usize) -> (Url, JoinHandle<Vec<(String, Instant)>>) {
    site_with_robots(expected, "200 OK")
}

fn site_with_robots(
    expected: usize,
    robots_status: &'static str,
) -> (Url, JoinHandle<Vec<(String, Instant)>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let worker = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut requests = Vec::new();
        while requests.len() < expected && Instant::now() < deadline {
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(error) => panic!("fixture accept: {error}"),
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let path = line.split_whitespace().nth(1).unwrap().to_owned();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            requests.push((path.clone(), Instant::now()));
            let (status, extra, body) = match path.as_str() {
                "/robots.txt" => (
                    robots_status,
                    "",
                    "User-agent: FerrousScrape\nDisallow: /blocked\nAllow: /blocked/open\n",
                ),
                "/start" => ("302 Found", "Location: /target\r\n", ""),
                "/escape" => (
                    "302 Found",
                    "Location: http://example.invalid/outside\r\n",
                    "",
                ),
                "/to-blocked" => ("302 Found", "Location: /blocked\r\n", ""),
                "/loop" => ("302 Found", "Location: /loop\r\n", ""),
                "/unavailable-robots" => ("500 Internal Server Error", "", ""),
                _ => ("200 OK", "", "page"),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\n{extra}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (base, worker)
}

fn fetcher(base: &Url, delay: Duration) -> PolicyFetcher {
    let scope = CrawlScope::new(
        std::slice::from_ref(base),
        vec![],
        2,
        10,
        DestinationPolicy::AllowPrivate,
    )
    .unwrap();
    PolicyFetcher::new(scope, FetchOptions::default(), delay).unwrap()
}

#[tokio::test]
async fn checks_redirects_robots_and_caches_rules() {
    let (base, worker) = site(4);
    let fetcher = fetcher(&base, Duration::ZERO);
    let page = fetcher
        .fetch(&base.join("start").unwrap(), 0)
        .await
        .unwrap();
    assert_eq!(page.page_address, base.join("start").unwrap().as_str());
    assert_eq!(page.final_address, base.join("target").unwrap().as_str());
    assert!(matches!(
        fetcher.fetch(&base.join("blocked").unwrap(), 0).await,
        Err(PolicyError::RobotsDenied)
    ));
    assert!(
        fetcher
            .fetch(&base.join("blocked/open").unwrap(), 0)
            .await
            .is_ok()
    );
    let requests = worker.join().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        ["/robots.txt", "/start", "/target", "/blocked/open"]
    );
}

#[tokio::test]
async fn rejects_redirect_escapes_and_loops_before_requesting_them() {
    let (base, worker) = site(4);
    let fetcher = fetcher(&base, Duration::ZERO);
    assert!(matches!(
        fetcher.fetch(&base.join("escape").unwrap(), 0).await,
        Err(PolicyError::Scope(ScopeError::Origin))
    ));
    assert!(matches!(
        fetcher.fetch(&base.join("to-blocked").unwrap(), 0).await,
        Err(PolicyError::RobotsDenied)
    ));
    assert!(matches!(
        fetcher.fetch(&base.join("loop").unwrap(), 0).await,
        Err(PolicyError::RedirectLoop)
    ));
    let requests = worker.join().unwrap();
    assert_eq!(
        requests
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        ["/robots.txt", "/escape", "/to-blocked", "/loop"]
    );
}

#[tokio::test]
async fn paces_robots_and_page_requests() {
    let (base, worker) = site(3);
    let delay = Duration::from_millis(50);
    let fetcher = fetcher(&base, delay);
    fetcher
        .fetch(&base.join("start").unwrap(), 0)
        .await
        .unwrap();
    let requests = worker.join().unwrap();
    for pair in requests.windows(2) {
        // Allow for small differences between dispatch and server observation.
        assert!(pair[1].1.duration_since(pair[0].1) >= Duration::from_millis(35));
    }
}

#[tokio::test]
async fn missing_robots_allows_but_server_errors_fail_closed() {
    let (base, worker) = site_with_robots(2, "404 Not Found");
    let fetcher = fetcher(&base, Duration::ZERO);
    assert!(fetcher.fetch(&base.join("page").unwrap(), 0).await.is_ok());
    assert_eq!(worker.join().unwrap().len(), 2);

    let (base, worker) = site_with_robots(1, "500 Internal Server Error");
    let fetcher = self::fetcher(&base, Duration::ZERO);
    for path in ["page", "other"] {
        assert!(matches!(
            fetcher.fetch(&base.join(path).unwrap(), 0).await,
            Err(PolicyError::RobotsUnavailable(_))
        ));
    }
    assert_eq!(worker.join().unwrap().len(), 1);
}

async fn serve(router: axum::Router) -> (Url, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, task)
}

#[tokio::test]
async fn follows_cross_origin_robots_and_applies_rules_to_original_origin() {
    use axum::{Router, response::Redirect, routing::get};
    let (rules, rules_task) = serve(Router::new().route(
        "/rules",
        get(|| async { "User-agent: *\nDisallow: /blocked" }),
    ))
    .await;
    let location = rules.join("rules").unwrap().to_string();
    let (base, task) = serve(
        Router::new()
            .route(
                "/robots.txt",
                get(move || async move { Redirect::permanent(&location) }),
            )
            .route("/page", get(|| async { "allowed" })),
    )
    .await;
    let fetcher = fetcher(&base, Duration::ZERO);
    assert!(matches!(
        fetcher.fetch(&base.join("blocked").unwrap(), 0).await,
        Err(PolicyError::RobotsDenied)
    ));
    assert_eq!(
        fetcher
            .fetch(&base.join("page").unwrap(), 0)
            .await
            .unwrap()
            .body,
        "allowed"
    );
    task.abort();
    rules_task.abort();
}

#[tokio::test]
async fn approves_only_configured_page_redirect_origins() {
    use axum::{Router, response::Redirect, routing::get};
    let (destination, destination_task) = serve(
        Router::new()
            .route(
                "/robots.txt",
                get(|| async { "User-agent: *\nDisallow: /blocked" }),
            )
            .route("/page", get(|| async { "canonical" })),
    )
    .await;
    let target = destination.join("page").unwrap().to_string();
    let (base, task) = serve(
        Router::new()
            .route("/robots.txt", get(|| async { "User-agent: *\nAllow: /" }))
            .route(
                "/start",
                get(move || async move { Redirect::permanent(&target) }),
            ),
    )
    .await;
    let start = base.join("start").unwrap();
    assert!(matches!(
        fetcher(&base, Duration::ZERO).fetch(&start, 0).await,
        Err(PolicyError::Scope(ScopeError::Origin))
    ));
    let scope = CrawlScope::new(
        std::slice::from_ref(&base),
        vec![],
        2,
        10,
        DestinationPolicy::AllowPrivate,
    )
    .unwrap()
    .with_redirect_origins(vec![destination.to_string()])
    .unwrap();
    let fetcher = PolicyFetcher::new(scope, FetchOptions::default(), Duration::ZERO).unwrap();
    let page = fetcher.fetch(&start, 0).await.unwrap();
    assert_eq!(page.page_address, start.as_str());
    assert_eq!(
        page.final_address,
        destination.join("page").unwrap().as_str()
    );
    assert!(matches!(
        fetcher
            .fetch(&destination.join("blocked").unwrap(), 1)
            .await,
        Err(PolicyError::RobotsDenied)
    ));
    task.abort();
    destination_task.abort();
}

#[tokio::test]
async fn rejects_robots_redirect_loops_and_non_http_destinations() {
    use axum::{Router, response::Redirect, routing::get};
    for location in ["/robots.txt", "file:///etc/passwd"] {
        let (base, task) = serve(Router::new().route(
            "/robots.txt",
            get(move || async move { Redirect::permanent(location) }),
        ))
        .await;
        assert!(matches!(
            fetcher(&base, Duration::ZERO).fetch(&base, 0).await,
            Err(PolicyError::RobotsUnavailable(_))
        ));
        task.abort();
    }
}

#[tokio::test]
async fn limits_robots_redirect_hops() {
    use axum::{Router, extract::Path, response::Redirect, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let (base, task) = serve(
        Router::new()
            .route(
                "/robots.txt",
                get(|| async { Redirect::permanent("/hop/0") }),
            )
            .route(
                "/hop/{n}",
                get(move |Path(n): Path<usize>| {
                    let counter = counter.clone();
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Redirect::permanent(&format!("/hop/{}", n + 1))
                    }
                }),
            ),
    )
    .await;
    let error = fetcher(&base, Duration::ZERO)
        .fetch(&base, 0)
        .await
        .unwrap_err();
    assert!(matches!(error, PolicyError::RobotsUnavailable(_)));
    assert!(error.to_string().contains("redirect limit"));
    assert_eq!(hits.load(Ordering::SeqCst), 5);
    task.abort();
}
