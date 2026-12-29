use ferrous_scrape::crawler::fetcher::{FetchError, FetchOptions, PageFetcher};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::Command,
    thread::{self, JoinHandle},
    time::Duration,
};

// Each response is served on a separate connection so tests do not depend on
// the operating system's connection reuse behavior.
fn serve(responses: Vec<&'static str>) -> (String, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            requests.push(request);
            stream.write_all(response.as_bytes()).unwrap();
        }
        requests
    });
    (format!("http://{address}"), worker)
}

#[tokio::test]
async fn reusable_fetcher_returns_metadata_and_sends_user_agent() {
    let response = "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello";
    let (base, worker) = serve(vec![response, response]);
    let fetcher = PageFetcher::new(FetchOptions {
        user_agent: "FixtureClient/1".into(),
        ..FetchOptions::default()
    })
    .unwrap();

    for path in ["/one", "/two"] {
        let url = format!("{base}{path}");
        let page = fetcher.fetch(&url).await.unwrap();
        assert_eq!(page.page_address, url);
        assert_eq!(page.final_address, url);
        assert_eq!(page.status_code, 200);
        assert_eq!(
            page.content_type.as_deref(),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(page.body, "hello");
    }
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| {
        request
            .to_lowercase()
            .contains("user-agent: fixtureclient/1")
    }));
}

#[tokio::test]
async fn reports_status_and_does_not_follow_redirects() {
    let (base, worker) = serve(vec![
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        "HTTP/1.1 302 Found\r\nLocation: /other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ]);
    let fetcher = PageFetcher::new(FetchOptions::default()).unwrap();
    assert!(matches!(
        fetcher.fetch(&base).await,
        Err(FetchError::Status { status: 404, .. })
    ));
    assert!(
        matches!(fetcher.fetch(&base).await, Err(FetchError::Redirect { status: 302, location: Some(location), .. }) if location == "/other")
    );
    assert_eq!(worker.join().unwrap().len(), 2);
}

#[tokio::test]
async fn rejects_unsupported_types_and_limits_unannounced_bodies() {
    let (base, worker) = serve(vec![
        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 3\r\nConnection: close\r\n\r\npng",
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n12345",
    ]);
    let fetcher = PageFetcher::new(FetchOptions {
        max_body_bytes: 4,
        ..FetchOptions::default()
    })
    .unwrap();
    assert!(matches!(
        fetcher.fetch(&base).await,
        Err(FetchError::UnsupportedContentType(_))
    ));
    assert!(matches!(
        fetcher.fetch(&base).await,
        Err(FetchError::BodyTooLarge { limit: 4 })
    ));
    worker.join().unwrap();
}

#[tokio::test]
async fn reports_connection_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let fetcher = PageFetcher::new(FetchOptions::default()).unwrap();
    assert!(matches!(
        fetcher.fetch(&format!("http://{address}")).await,
        Err(FetchError::Http(_))
    ));
}

#[tokio::test]
async fn timeout_is_applied() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let worker = thread::spawn(move || {
        let (_stream, _) = listener.accept().unwrap();
        thread::sleep(Duration::from_millis(250));
    });
    let fetcher = PageFetcher::new(FetchOptions {
        timeout: Duration::from_millis(80),
        ..FetchOptions::default()
    })
    .unwrap();
    assert!(
        matches!(fetcher.fetch(&format!("http://{address}")).await, Err(FetchError::Http(error)) if error.is_timeout())
    );
    worker.join().unwrap();
}

#[test]
fn cli_separates_data_and_errors() {
    let (base, worker) = serve(vec![
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ]);
    let binary = env!("CARGO_BIN_EXE_ferrous_scrape");
    let success = Command::new(binary).arg(&base).output().unwrap();
    assert!(success.status.success());
    assert_eq!(success.stdout, b"hello");
    assert!(success.stderr.is_empty());
    let failure = Command::new(binary).arg(&base).output().unwrap();
    assert!(!failure.status.success());
    assert!(failure.stdout.is_empty());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("HTTP 500"));
    worker.join().unwrap();
}
