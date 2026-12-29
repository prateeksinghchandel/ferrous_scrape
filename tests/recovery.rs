mod common;

use ferrous_scrape::crawler::{
    crawl::{CrawlCheckpoint, CrawlEvent, CrawlRuntime, Crawler, StopReason},
    fetcher::FetchOptions,
    scope::{CrawlScope, DestinationPolicy},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use url::Url;

fn scope(seed: &Url) -> CrawlScope {
    CrawlScope::new(
        std::slice::from_ref(seed),
        vec![],
        2,
        20,
        DestinationPolicy::AllowPrivate,
    )
    .unwrap()
}

#[tokio::test]
async fn checkpoint_restores_pending_targets_and_rejects_changed_scope() {
    let site = common::linked_site();
    let seeds = std::slice::from_ref(&site.base);
    let mut crawler = Crawler::with_runtime(
        seeds,
        scope(&site.base),
        FetchOptions::default(),
        Duration::ZERO,
        CrawlRuntime {
            concurrency: 3,
            ..CrawlRuntime::default()
        },
    )
    .unwrap();
    assert!(matches!(
        crawler.next_event().await,
        Some(CrawlEvent::Page { .. })
    ));
    let bytes = serde_json::to_vec(&crawler.checkpoint()).unwrap();
    drop(crawler);
    let checkpoint: CrawlCheckpoint = serde_json::from_slice(&bytes).unwrap();
    let changed = CrawlScope::new(seeds, vec![], 1, 20, DestinationPolicy::AllowPrivate).unwrap();
    assert!(
        Crawler::resume(
            checkpoint,
            seeds,
            changed,
            FetchOptions::default(),
            Duration::ZERO,
            CrawlRuntime::default()
        )
        .is_err()
    );
    let checkpoint: CrawlCheckpoint = serde_json::from_slice(&bytes).unwrap();
    let mut restored = Crawler::resume(
        checkpoint,
        seeds,
        scope(&site.base),
        FetchOptions::default(),
        Duration::ZERO,
        CrawlRuntime::default(),
    )
    .unwrap();
    while restored.next_event().await.is_some() {}
    assert_eq!(restored.summary().scheduled, 5);
    assert_eq!(restored.summary().fetched, 3);
    assert_eq!(restored.summary().failed, 2);
    assert_eq!(restored.summary().stop_reason, Some(StopReason::Exhausted));
}

#[tokio::test]
async fn bounds_parallel_requests_and_retries_transient_status() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let seed = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let flaky = Arc::new(AtomicUsize::new(0));
    let server = {
        let active = active.clone();
        let peak = peak.clone();
        let flaky = flaky.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let active = active.clone();
                let peak = peak.clone();
                let flaky = flaky.clone();
                tokio::spawn(async move {
                    let mut bytes = [0; 2048];
                    let count = stream.read(&mut bytes).await.unwrap_or(0);
                    let request = String::from_utf8_lossy(&bytes[..count]);
                    let path = request.split_whitespace().nth(1).unwrap_or("/");
                    let (status, body) = match path {
                        "/robots.txt" => ("200 OK", "User-agent: *\nAllow: /"),
                        "/" => (
                            "200 OK",
                            r#"<a href="/a">a</a><a href="/b">b</a><a href="/flaky">f</a>"#,
                        ),
                        "/flaky" if flaky.fetch_add(1, Ordering::SeqCst) == 0 => {
                            ("503 Unavailable", "")
                        }
                        _ => ("200 OK", "done"),
                    };
                    if path != "/" && path != "/robots.txt" {
                        let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(n, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                    }
                    let content_type = if path == "/robots.txt" {
                        "text/plain"
                    } else {
                        "text/html"
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        })
    };
    let start = std::time::Instant::now();
    let mut sequential = Crawler::with_runtime(
        std::slice::from_ref(&seed),
        scope(&seed),
        FetchOptions::default(),
        Duration::ZERO,
        CrawlRuntime {
            concurrency: 1,
            max_retries: 1,
            retry_backoff: Duration::from_millis(1),
        },
    )
    .unwrap();
    while sequential.next_event().await.is_some() {}
    let sequential_time = start.elapsed();
    assert_eq!(sequential.summary().fetched, 4);
    assert_eq!(peak.load(Ordering::SeqCst), 1);
    peak.store(0, Ordering::SeqCst);
    flaky.store(0, Ordering::SeqCst);
    let start = std::time::Instant::now();
    let mut crawler = Crawler::with_runtime(
        std::slice::from_ref(&seed),
        scope(&seed),
        FetchOptions::default(),
        Duration::ZERO,
        CrawlRuntime {
            concurrency: 2,
            max_retries: 1,
            retry_backoff: Duration::from_millis(1),
        },
    )
    .unwrap();
    while crawler.next_event().await.is_some() {}
    eprintln!(
        "fixture timing: sequential={sequential_time:?}, concurrent={:?}",
        start.elapsed()
    );
    server.abort();
    assert_eq!(crawler.summary().fetched, 4);
    assert_eq!(crawler.summary().failed, 0);
    assert_eq!(flaky.load(Ordering::SeqCst), 2);
    assert_eq!(peak.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cli_rejects_unbound_legacy_checkpoints() {
    use std::{
        fs,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };
    let site = common::linked_site();
    let mut crawler = Crawler::new(
        std::slice::from_ref(&site.base),
        CrawlScope::new(
            std::slice::from_ref(&site.base),
            vec![],
            2,
            20,
            DestinationPolicy::AllowPrivate,
        )
        .unwrap(),
        FetchOptions::default(),
        Duration::ZERO,
    )
    .unwrap();
    assert!(crawler.next_event().await.is_some());
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("ferrous-recovery-{}-{unique}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let checkpoint = directory.join("checkpoint.json");
    let output = directory.join("records.ndjson");
    let config = directory.join("config.yaml");
    fs::write(
        &checkpoint,
        serde_json::to_vec(&crawler.checkpoint()).unwrap(),
    )
    .unwrap();
    fs::write(&output, "{\"previous\":true}\n").unwrap();
    fs::write(&config, format!("start_urls: ['{}']\nscope: {{max_depth: 2, max_pages: 20, allow_private: true}}\ncrawler: {{delay_ms: 0}}\n", site.base)).unwrap();
    drop(crawler);
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
            .arg("scrape")
            .arg("--config")
            .arg(&config)
            .arg("--resume")
            .arg(&checkpoint)
            .arg("--checkpoint-every")
            .arg("2")
            .arg("--output")
            .arg(&output)
            .output()
            .unwrap()
    };
    let before = fs::read(&checkpoint).unwrap();
    let first = run();
    assert_eq!(first.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&first.stderr).contains("legacy checkpoint"));
    assert_eq!(fs::read(&checkpoint).unwrap(), before);
    assert_eq!(
        fs::read_to_string(&output).unwrap(),
        "{\"previous\":true}\n"
    );
    fs::remove_dir_all(&directory).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn interrupt_flushes_checkpoint_and_resumes() {
    use std::{
        fs,
        process::{Command, Stdio},
        time::{SystemTime, UNIX_EPOCH},
    };
    use tokio::sync::oneshot;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let seed = format!("http://{}/", listener.local_addr().unwrap());
    let (started_tx, started_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut started = Some(started_tx);
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 2048];
            let count = stream.read(&mut bytes).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&bytes[..count]);
            let path = request.split_whitespace().nth(1).unwrap_or("/");
            if path == "/slow" && started.is_some() {
                started.take().unwrap().send(()).unwrap();
                tokio::spawn(async move {
                    std::future::pending::<()>().await;
                    drop(stream);
                });
                continue;
            }
            let (status, body) = match path {
                "/robots.txt" => ("404 Not Found", ""),
                "/" => ("200 OK", "<a href='/slow'>next</a>"),
                _ => ("200 OK", "finished"),
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("ferrous-interrupt-{}-{unique}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let checkpoint = dir.join("checkpoint.json");
    let output = dir.join("output.ndjson");
    let command = |mode: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"));
        cmd.args([
            "scrape",
            "--url",
            &seed,
            "--allow-private",
            "--max-depth",
            "1",
            "--format",
            "ndjson",
            "--output",
        ])
        .arg(&output)
        .arg(mode)
        .arg(&checkpoint)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        cmd
    };
    let mut child = command("--checkpoint").spawn().unwrap();
    tokio::time::timeout(Duration::from_secs(10), started_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(
        Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    let status = tokio::task::spawn_blocking(move || child.wait().unwrap())
        .await
        .unwrap();
    assert_eq!(status.code(), Some(130));
    assert_eq!(fs::read_to_string(&output).unwrap().lines().count(), 1);
    let checkpoint_before = fs::read(&checkpoint).unwrap();
    let original = fs::read(&output).unwrap();
    let other = dir.join("other.ndjson");
    fs::write(&other, []).unwrap();
    let rejected = |mut cmd: Command| {
        let result = cmd.output().unwrap();
        assert_eq!(
            result.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    let mut wrong = command("--resume");
    wrong.arg("--output").arg(&other);
    rejected(wrong);
    assert!(fs::read(&other).unwrap().is_empty());
    let mut changed = command("--resume");
    let settings = dir.join("settings.yaml");
    fs::write(&settings, "extraction: {automatic: false}\n").unwrap();
    changed.arg("--config").arg(&settings);
    rejected(changed);
    fs::write(&output, b"unexpected length").unwrap();
    rejected(command("--resume"));
    fs::write(&output, &original).unwrap();
    let backup = dir.join("original-backup");
    fs::rename(&output, &backup).unwrap();
    fs::write(&output, &original).unwrap();
    rejected(command("--resume"));
    fs::remove_file(&output).unwrap();
    rejected(command("--resume"));
    fs::rename(&backup, &output).unwrap();
    assert_eq!(fs::read(&checkpoint).unwrap(), checkpoint_before);
    let no_output = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
        .args(["scrape", "--url", &seed, "--allow-private", "--resume"])
        .arg(&checkpoint)
        .output()
        .unwrap();
    assert_eq!(no_output.status.code(), Some(1));
    assert_eq!(fs::read(&checkpoint).unwrap(), checkpoint_before);
    let status = tokio::task::spawn_blocking({
        let mut cmd = command("--resume");
        move || cmd.status().unwrap()
    })
    .await
    .unwrap();
    assert!(status.success());
    assert_eq!(fs::read_to_string(&output).unwrap().lines().count(), 2);
    server.abort();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn checkpoint_startup_errors_leave_no_checkpoint() {
    use std::{
        fs,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("ferrous-startup-{}-{unique}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let checkpoint = dir.join("checkpoint.json");
    let binary = env!("CARGO_BIN_EXE_ferrous_scrape");
    let result = Command::new(binary)
        .args([
            "scrape",
            "--url",
            "http://127.0.0.1/",
            "--allow-private",
            "--checkpoint",
        ])
        .arg(&checkpoint)
        .arg("--output")
        .arg(&dir)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(!checkpoint.exists());
    let result = Command::new(binary)
        .args([
            "scrape",
            "--url",
            "http://127.0.0.1/",
            "--allow-private",
            "--checkpoint",
        ])
        .arg(&checkpoint)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(!checkpoint.exists());
    #[cfg(unix)]
    {
        let alias = dir.join("alias");
        fs::write(&checkpoint, b"untouched").unwrap();
        fs::hard_link(&checkpoint, &alias).unwrap();
        let result = Command::new(binary)
            .args([
                "scrape",
                "--url",
                "http://127.0.0.1/",
                "--allow-private",
                "--resume",
            ])
            .arg(&checkpoint)
            .arg("--output")
            .arg(&alias)
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert_eq!(fs::read(&checkpoint).unwrap(), b"untouched");
    }
    fs::remove_dir_all(dir).unwrap();
}
