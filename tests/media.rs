#![cfg(unix)]

use ferrous_scrape::{
    crawler::{
        fetcher::FetchOptions,
        media::{MediaDiscovery, MediaKind},
        policy::PolicyFetcher,
        scope::{CrawlScope, DestinationPolicy},
    },
    media::{DownloadLimits, Downloader},
};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

fn temporary_root() -> PathBuf {
    std::env::temp_dir().join(format!(
        "ferrous-media-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

#[tokio::test]
async fn downloads_streams_and_rejects_unsafe_assets() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 2048];
            let n = stream.read(&mut bytes).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&bytes[..n]);
            let path = request.split_whitespace().nth(1).unwrap_or("/");
            let (status, headers, body) = match path {
                "/robots.txt" => ("404 Not Found", "", &b""[..]),
                "/large" => (
                    "200 OK",
                    "Content-Type: image/png\r\n",
                    &b"too-large-data"[..],
                ),
                "/bad" => ("200 OK", "Content-Type: text/html\r\n", &b"no"[..]),
                "/escape" => (
                    "302 Found",
                    "Location: http://example.invalid/image\r\n",
                    &b""[..],
                ),
                _ => ("200 OK", "Content-Type: image/png\r\n", &b"png-data"[..]),
            };
            let header = format!(
                "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(body).await;
        }
    });
    let scope = CrawlScope::new(
        std::slice::from_ref(&base),
        vec![],
        0,
        1,
        DestinationPolicy::AllowPrivate,
    )
    .unwrap();
    let policy = PolicyFetcher::new(scope, FetchOptions::default(), Duration::ZERO).unwrap();
    let root = temporary_root();
    let downloader = Downloader::new(
        policy,
        &root,
        DownloadLimits {
            max_file_bytes: 10,
            max_total_bytes: 100,
            concurrency: 2,
        },
    )
    .unwrap();
    let discovery = |path: &str| MediaDiscovery {
        url: base.join(path).unwrap(),
        source_page: base.clone(),
        kind: MediaKind::Image,
    };
    let entry = downloader.download(discovery("image")).await;
    assert!(entry.error.is_none(), "{:?}", entry.error);
    assert_eq!(entry.size, 8);
    assert_eq!(
        fs::read(root.join(entry.path.as_ref().unwrap())).unwrap(),
        b"png-data"
    );
    assert_eq!(entry.sha256.as_ref().unwrap().len(), 64);
    let duplicate = downloader.download(discovery("same")).await;
    assert_eq!(entry.path, duplicate.path);
    for path in ["large", "bad", "escape"] {
        assert!(downloader.download(discovery(path)).await.error.is_some());
    }
    assert_eq!(fs::read_dir(root.join("images")).unwrap().count(), 1);
    server.abort();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rejects_symlink_output_roots() {
    use std::os::unix::fs::symlink;
    let root = temporary_root();
    fs::create_dir(&root).unwrap();
    symlink(&root, root.join("link")).unwrap();
    let seed = Url::parse("https://example.org/").unwrap();
    let scope = CrawlScope::new(&[seed], vec![], 0, 1, DestinationPolicy::PublicOnly).unwrap();
    let policy = PolicyFetcher::new(scope, FetchOptions::default(), Duration::ZERO).unwrap();
    assert!(Downloader::new(policy, &root.join("link"), DownloadLimits::default()).is_err());
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn page_and_asset_policies_share_host_pacing_with_separate_scopes() {
    use ferrous_scrape::crawler::policy::RequestPacer;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let page = Url::parse(&format!("http://{}/", first.local_addr().unwrap())).unwrap();
    let asset = Url::parse(&format!("http://{}/asset", second.local_addr().unwrap())).unwrap();
    let times = Arc::new(Mutex::new(Vec::new()));
    let mut servers = Vec::new();
    for listener in [first, second] {
        let times = times.clone();
        servers.push(tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 2048];
                let n = stream.read(&mut bytes).await.unwrap_or(0);
                times.lock().unwrap().push(Instant::now());
                let request = String::from_utf8_lossy(&bytes[..n]);
                let (status, mime, body) = if request.starts_with("GET /robots.txt ") {
                    ("404 Not Found", "text/plain", "")
                } else if request.starts_with("GET /asset ") {
                    ("200 OK", "image/png", "data")
                } else {
                    ("200 OK", "text/html", "page")
                };
                let response = format!("HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(response.as_bytes()).await;
            }
        }));
    }
    let scope = CrawlScope::new(
        std::slice::from_ref(&page),
        vec![],
        1,
        5,
        DestinationPolicy::AllowPrivate,
    )
    .unwrap();
    let asset_scope = scope
        .clone()
        .with_redirect_origins(vec![asset.origin().ascii_serialization()])
        .unwrap();
    let pacer = RequestPacer::new(Duration::from_millis(90));
    let pages = PolicyFetcher::with_pacer(scope, FetchOptions::default(), pacer.clone()).unwrap();
    let assets = PolicyFetcher::with_pacer(asset_scope, FetchOptions::default(), pacer).unwrap();
    assert!(pages.fetch(&asset, 0).await.is_err());
    pages.fetch(&page, 0).await.unwrap();
    assets.open_media(&asset).await.unwrap();
    let times = times.lock().unwrap();
    assert_eq!(times.len(), 4);
    for pair in times.windows(2) {
        assert!(pair[1].duration_since(pair[0]) >= Duration::from_millis(65));
    }
    for server in servers {
        server.abort();
    }
}

#[tokio::test]
async fn resumes_only_verified_assets_and_discards_torn_tail() {
    use std::io::Write;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 2048];
            let n = stream.read(&mut bytes).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&bytes[..n]);
            let response = if request.starts_with("GET /robots.txt ") {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata"
            };
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    let root = temporary_root();
    let make = || {
        let scope = CrawlScope::new(
            std::slice::from_ref(&base),
            vec![],
            0,
            1,
            DestinationPolicy::AllowPrivate,
        )
        .unwrap();
        let policy = PolicyFetcher::new(scope, FetchOptions::default(), Duration::ZERO).unwrap();
        Downloader::new(policy, &root, DownloadLimits::default()).unwrap()
    };
    let downloader = std::sync::Arc::new(make());
    let discovery = MediaDiscovery {
        url: base.join("asset").unwrap(),
        source_page: base.clone(),
        kind: MediaKind::Image,
    };
    let entry = downloader.download(discovery.clone()).await;
    let mut manifest = downloader.manifest().unwrap();
    serde_json::to_writer(&mut manifest, &entry).unwrap();
    manifest.write_all(b"\n{partial").unwrap();
    drop(manifest);
    let (manifest, mut seen) = downloader.resume_manifest().unwrap();
    assert!(downloader.resume_manifest().is_err());
    assert!(seen.contains(discovery.url.as_str()));
    assert!(
        downloader
            .download_all(vec![discovery], &mut seen)
            .await
            .unwrap()
            .is_empty()
    );
    drop(manifest);
    fs::write(root.join(entry.path.unwrap()), b"oops").unwrap();
    assert!(downloader.resume_manifest().is_err());
    server.abort();
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn media_cli_downloads_and_resumes_without_refetching_assets() {
    use std::{
        process::Command,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    let asset_requests = Arc::new(AtomicUsize::new(0));
    let count = asset_requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 2048];
            let n = stream.read(&mut bytes).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&bytes[..n]);
            let path = request.split_whitespace().nth(1).unwrap_or("/");
            let (status, mime, body) = match path {
                "/robots.txt" => ("404 Not Found", "text/plain", ""),
                "/" => (
                    "200 OK",
                    "text/html",
                    "<img src='/asset.png'><a href='/report.pdf'>Report</a><a href='/opaque'>Binary</a>",
                ),
                "/opaque" => ("200 OK", "application/octet-stream", "binary"),
                "/asset.png" => {
                    count.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "image/png", "image")
                }
                "/report.pdf" => {
                    count.fetch_add(1, Ordering::SeqCst);
                    ("200 OK", "application/pdf", "document")
                }
                _ => ("404 Not Found", "text/plain", ""),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    let root = temporary_root();
    for resume in [false, true] {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"));
        cmd.args([
            "media",
            "--url",
            &base,
            "--allow-private",
            "--delay-ms",
            "0",
            "--document-extension",
            "pdf",
            "--output-dir",
        ])
        .arg(&root);
        if resume {
            cmd.arg("--resume");
        }
        let output = tokio::task::spawn_blocking(move || cmd.output().unwrap())
            .await
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(asset_requests.load(Ordering::SeqCst), 2);
    }
    assert_eq!(
        fs::read_to_string(root.join("manifest.ndjson"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    let failed_root = temporary_root();
    let failed_url = format!("{base}missing");
    let failed_output = failed_root.clone();
    let status = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
            .args([
                "media",
                "--url",
                &failed_url,
                "--allow-private",
                "--delay-ms",
                "0",
                "--output-dir",
            ])
            .arg(failed_output)
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(status.status.code(), Some(2));
    fs::remove_dir_all(failed_root).unwrap();
    server.abort();
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn interrupted_download_commits_completed_assets_and_retries_stalled_assets() {
    use std::{
        process::{Command, Stdio},
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/", listener.local_addr().unwrap());
    let good = Arc::new(AtomicUsize::new(0));
    let slow = Arc::new(AtomicUsize::new(0));
    let resume = Arc::new(AtomicBool::new(false));
    let server = {
        let (good, slow, resume) = (good.clone(), slow.clone(), resume.clone());
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (good, slow, resume) = (good.clone(), slow.clone(), resume.clone());
                tokio::spawn(async move {
                    let mut bytes = [0; 2048];
                    let n = stream.read(&mut bytes).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&bytes[..n]);
                    let (status, mime, body) = match request
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                    {
                        "/robots.txt" => ("404 Not Found", "text/plain", ""),
                        "/" => ("200 OK", "text/html", "<img src='/good'><img src='/slow'>"),
                        "/good" => {
                            good.fetch_add(1, Ordering::SeqCst);
                            ("200 OK", "image/png", "good")
                        }
                        "/slow" => {
                            slow.fetch_add(1, Ordering::SeqCst);
                            if !resume.load(Ordering::SeqCst) {
                                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 8\r\nConnection: close\r\n\r\npart").await;
                                tokio::time::sleep(Duration::from_secs(30)).await;
                                return;
                            }
                            ("200 OK", "image/png", "complete")
                        }
                        _ => ("404 Not Found", "text/plain", ""),
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        })
    };
    let root = temporary_root();
    let command = |resume: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"));
        cmd.args([
            "media",
            "--url",
            &base,
            "--allow-private",
            "--delay-ms",
            "0",
            "--output-dir",
        ])
        .arg(&root)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        if resume {
            cmd.arg("--resume");
        }
        cmd
    };
    let mut child = command(false).spawn().unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let committed = fs::read_to_string(root.join("manifest.ndjson")).unwrap_or_default();
            if committed.lines().count() == 1 && slow.load(Ordering::SeqCst) == 1 {
                break;
            }
            assert!(child.try_wait().unwrap().is_none());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(status.code(), Some(130));
    assert_eq!(
        fs::read_to_string(root.join("manifest.ndjson"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert!(fs::read_dir(root.join("images")).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".partial-")
    }));
    resume.store(true, Ordering::SeqCst);
    let mut child = command(true).spawn().unwrap();
    let status = tokio::task::spawn_blocking(move || child.wait().unwrap())
        .await
        .unwrap();
    assert!(status.success());
    assert_eq!(good.load(Ordering::SeqCst), 1);
    assert_eq!(slow.load(Ordering::SeqCst), 2);
    assert_eq!(
        fs::read_to_string(root.join("manifest.ndjson"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    server.abort();
    fs::remove_dir_all(root).unwrap();
}
