//! CLI for direct media downloads.

use super::{DownloadLimits, Downloader};
use crate::crawler::{
    crawl::{CrawlEvent, CrawlRuntime, Crawler},
    fetcher::FetchOptions,
    media::discover_media,
    parser::parse_document,
    policy::{PolicyFetcher, RequestPacer},
    scope::{CrawlScope, DestinationPolicy},
};
use std::{
    collections::HashSet, error::Error, io::Write, path::PathBuf, sync::Arc, time::Duration,
};
use tokio::sync::watch;
use url::Url;

async fn shutdown_requested(receiver: &mut watch::Receiver<bool>) {
    let _ = receiver.wait_for(|requested| *requested).await;
}

const HELP: &str = "Usage: ferrous_scrape media --url URL --output-dir DIR [options]
  --resume                    Resume from the existing manifest
  --asset-origin ORIGIN       Approve an additional asset origin, repeatable
  --document-extension EXT    Discover linked documents with this extension
  --max-file-bytes N          Maximum bytes per file
  --max-total-bytes N         Maximum downloaded bytes per run
  --concurrency N             Simultaneous downloads, 1–8
  --max-depth N               Page crawl depth
  --max-pages N               Page crawl limit
  --delay-ms N                Per-host request delay
  --allow-private             Permit trusted local destinations
";

pub async fn run(mut args: impl Iterator<Item = String>) -> Result<i32, Box<dyn Error>> {
    let mut seed = None;
    let mut root: Option<PathBuf> = None;
    let mut origins = Vec::new();
    let mut extensions = Vec::new();
    let mut limits = DownloadLimits::default();
    let mut depth = 2;
    let mut pages = 100;
    let mut delay = 500;
    let mut private = false;
    let mut resume = false;
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("{HELP}");
            return Ok(0);
        }
        if arg == "--resume" {
            resume = true;
            continue;
        }
        if arg == "--allow-private" {
            private = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {arg}"))?;
        match arg.as_str() {
            "--url" => seed = Some(Url::parse(&value)?),
            "--output-dir" => root = Some(value.into()),
            "--asset-origin" => origins.push(value),
            "--document-extension" => {
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    return Err("document extension must be alphanumeric".into());
                }
                extensions.push(value);
            }
            "--max-file-bytes" => limits.max_file_bytes = value.parse()?,
            "--max-total-bytes" => limits.max_total_bytes = value.parse()?,
            "--concurrency" => limits.concurrency = value.parse()?,
            "--max-depth" => depth = value.parse()?,
            "--max-pages" => pages = value.parse()?,
            "--delay-ms" => delay = value.parse()?,
            _ => return Err(format!("unknown option {arg}\n{HELP}").into()),
        }
    }
    let seed = seed.ok_or("--url is required")?;
    let root = root.ok_or("--output-dir is required")?;
    let destination = if private {
        DestinationPolicy::AllowPrivate
    } else {
        DestinationPolicy::PublicOnly
    };
    let seeds = std::slice::from_ref(&seed);
    let page_scope = CrawlScope::new(seeds, vec![], depth, pages, destination)?;
    let asset_scope = page_scope.clone().with_redirect_origins(origins)?;
    let pause = Duration::from_millis(delay);
    let pacer = RequestPacer::new(pause);
    let policy = PolicyFetcher::with_pacer(asset_scope, FetchOptions::default(), pacer.clone())?;
    let downloader = Arc::new(Downloader::new(policy, &root, limits)?);
    let (mut manifest, mut seen) = if resume {
        downloader.resume_manifest()?
    } else {
        (downloader.manifest()?, HashSet::new())
    };
    let mut crawler = Crawler::with_pacer(
        seeds,
        page_scope,
        FetchOptions::default(),
        pacer,
        CrawlRuntime::default(),
    )?;
    crawler.set_media_mode(extensions.clone());
    let (shutdown_sender, mut shutdown) = watch::channel(false);
    let signal = tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            shutdown_sender.send_replace(true);
        }
    });
    let mut failed = false;
    let mut interrupted = false;
    loop {
        let event = tokio::select! {
            biased;
            _ = shutdown_requested(&mut shutdown) => {
                interrupted = true;
                crawler.cancellation_handle().cancel();
                let _ = crawler.next_event().await;
                break;
            }
            event = crawler.next_event_with(|page, document| {
                let parsed =
                    parse_document(document, &page.final_address).expect("validated page URL");
                discover_media(
                    document,
                    &parsed.base_url,
                    &parsed.document_url,
                    &extensions,
                )
            }) => event,
        };
        let Some((event, discoveries)) = event else {
            break;
        };
        match event {
            CrawlEvent::Page { .. } => {
                let completed = downloader
                    .download_all_with(
                        discoveries.unwrap_or_default(),
                        &mut seen,
                        shutdown_requested(&mut shutdown),
                        |entry| {
                            failed |= entry.error.is_some();
                            let mut line = serde_json::to_vec(&entry)?;
                            line.push(b'\n');
                            manifest.write_all(&line)?;
                            manifest.flush()?;
                            manifest.sync_data()
                        },
                    )
                    .await?;
                if !completed {
                    interrupted = true;
                    crawler.cancellation_handle().cancel();
                    let _ = crawler.next_event().await;
                    break;
                }
            }
            CrawlEvent::Failure { target, error } => {
                failed = true;
                eprintln!("{}: {error}", target.url);
            }
            CrawlEvent::Skipped { .. } => {}
        }
    }
    signal.abort();
    manifest.sync_all()?;
    Ok(if interrupted {
        130
    } else if failed {
        2
    } else {
        0
    })
}
