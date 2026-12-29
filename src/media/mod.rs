//! Bounded, policy-checked downloads of direct media files.

pub mod cli;
mod storage;

use crate::crawler::{media::MediaDiscovery, policy::PolicyFetcher};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    future::Future,
    io::{self, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use storage::{Storage, hex, read_manifest};
use tokio::task::JoinSet;

#[derive(Debug, Clone, Copy)]
pub struct DownloadLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub concurrency: usize,
}

impl Default for DownloadLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 32 * 1024 * 1024,
            max_total_bytes: 256 * 1024 * 1024,
            concurrency: 2,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub version: u32,
    pub source_page: String,
    pub url: String,
    pub final_url: Option<String>,
    pub path: Option<String>,
    pub content_type: Option<String>,
    pub size: u64,
    pub sha256: Option<String>,
    pub error: Option<String>,
}

pub struct Downloader {
    policy: PolicyFetcher,
    storage: Storage,
    limits: DownloadLimits,
    received: AtomicU64,
}

impl Downloader {
    pub fn new(policy: PolicyFetcher, root: &Path, limits: DownloadLimits) -> io::Result<Self> {
        if limits.max_file_bytes == 0
            || limits.max_total_bytes == 0
            || !(1..=8).contains(&limits.concurrency)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid download limits",
            ));
        }
        Ok(Self {
            policy,
            storage: Storage::new(root)?,
            limits,
            received: AtomicU64::new(0),
        })
    }

    pub fn manifest(&self) -> io::Result<std::fs::File> {
        self.storage.manifest_new()
    }

    /// Reuse only completed entries whose content still matches the manifest.
    /// Failed entries are retried. A torn final line is discarded.
    pub fn resume_manifest(&self) -> io::Result<(std::fs::File, HashSet<String>)> {
        let mut file = self.storage.manifest_resume()?;
        let bytes = read_manifest(&mut file)?;
        let mut seen = HashSet::new();
        for line in bytes.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
            let entry: ManifestEntry = serde_json::from_slice(line)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if entry.version != 1 {
                return Err(io::Error::other("unsupported manifest version"));
            }
            if entry.error.is_some() {
                continue;
            }
            let hash = entry
                .sha256
                .as_deref()
                .ok_or_else(|| io::Error::other("missing asset hash"))?;
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(io::Error::other("invalid asset hash"));
            }
            let (category, extension) = entry
                .content_type
                .as_deref()
                .and_then(media_type)
                .ok_or_else(|| io::Error::other("invalid asset content type"))?;
            let filename = format!("{hash}.{extension}");
            if entry.path.as_deref() != Some(format!("{category}/{filename}").as_str()) {
                return Err(io::Error::other("invalid asset path"));
            }
            self.storage.verify(category, &filename, hash, entry.size)?;
            seen.insert(entry.url);
        }
        Ok((file, seen))
    }

    pub async fn download(&self, discovery: MediaDiscovery) -> ManifestEntry {
        let mut entry = ManifestEntry {
            version: 1,
            source_page: discovery.source_page.to_string(),
            url: discovery.url.to_string(),
            final_url: None,
            path: None,
            content_type: None,
            size: 0,
            sha256: None,
            error: None,
        };
        if let Err(error) = self.download_inner(&discovery, &mut entry).await {
            entry.error = Some(error.to_string());
        }
        entry
    }

    async fn download_inner(
        &self,
        discovery: &MediaDiscovery,
        entry: &mut ManifestEntry,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let (url, mut response) = self
            .policy
            .open_media(&discovery.url)
            .await
            .map_err(|error| io::Error::other(error.to_string()))?;
        entry.final_url = Some(url.to_string());
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        entry.content_type = Some(content_type.clone());
        let (category, extension) =
            media_type(&content_type).ok_or("unsupported media content type")?;
        if response
            .content_length()
            .is_some_and(|n| n > self.limits.max_file_bytes)
        {
            return Err("file size limit exceeded".into());
        }
        let mut temporary = self.storage.temporary(category)?;
        let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
        while let Some(chunk) = response.chunk().await? {
            let length = chunk.len() as u64;
            if length > self.limits.max_file_bytes.saturating_sub(entry.size) {
                return Err("file size limit exceeded".into());
            }
            self.received
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                    n.checked_add(length)
                        .filter(|total| *total <= self.limits.max_total_bytes)
                })
                .map_err(|_| "total size limit exceeded")?;
            temporary.file.write_all(&chunk)?;
            digest.update(&chunk);
            entry.size += length;
        }
        let hash = hex(digest.finish().as_ref());
        entry.path = Some(temporary.finish(&hash, extension)?);
        entry.sha256 = Some(hash);
        Ok(())
    }

    /// Download unique URLs with bounded concurrency.
    pub async fn download_all(
        self: &Arc<Self>,
        discoveries: Vec<MediaDiscovery>,
        seen: &mut HashSet<String>,
    ) -> io::Result<Vec<ManifestEntry>> {
        let mut results = Vec::new();
        self.download_all_with(discoveries, seen, std::future::pending(), |entry| {
            results.push(entry);
            Ok(())
        })
        .await?;
        Ok(results)
    }

    /// Commit each outcome as it completes. Returns false after cancellation.
    /// In-flight tasks are joined after aborting so temporary files are cleaned up.
    pub async fn download_all_with(
        self: &Arc<Self>,
        discoveries: Vec<MediaDiscovery>,
        seen: &mut HashSet<String>,
        cancellation: impl Future<Output = ()>,
        mut commit: impl FnMut(ManifestEntry) -> io::Result<()>,
    ) -> io::Result<bool> {
        tokio::pin!(cancellation);
        let mut tasks = JoinSet::new();
        let mut discoveries = discoveries.into_iter();
        let mut exhausted = false;
        loop {
            while !exhausted && tasks.len() < self.limits.concurrency {
                match discoveries.next() {
                    Some(discovery) if seen.insert(discovery.url.to_string()) => {
                        let downloader = self.clone();
                        tasks.spawn(async move { downloader.download(discovery).await });
                    }
                    Some(_) => {}
                    None => exhausted = true,
                }
            }
            if tasks.is_empty() {
                return Ok(true);
            }
            let result = tokio::select! {
                biased;
                _ = &mut cancellation => {
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    return Ok(false);
                }
                result = tasks.join_next() => result.expect("nonempty task set"),
            };
            let entry = result.map_err(io::Error::other)?;
            if let Err(error) = commit(entry) {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                return Err(error);
            }
        }
    }
}

fn media_type(value: &str) -> Option<(&'static str, &'static str)> {
    Some(match value {
        "image/jpeg" => ("images", "jpg"),
        "image/png" => ("images", "png"),
        "image/gif" => ("images", "gif"),
        "image/webp" => ("images", "webp"),
        "image/avif" => ("images", "avif"),
        "image/svg+xml" => ("images", "svg"),
        "video/mp4" => ("videos", "mp4"),
        "video/webm" => ("videos", "webm"),
        "audio/mpeg" => ("audio", "mp3"),
        "audio/ogg" => ("audio", "ogg"),
        "audio/wav" | "audio/x-wav" => ("audio", "wav"),
        "application/pdf" => ("documents", "pdf"),
        "application/msword" => ("documents", "doc"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            ("documents", "docx")
        }
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => {
            ("documents", "xlsx")
        }
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            ("documents", "pptx")
        }
        "text/plain" => ("documents", "txt"),
        "text/csv" => ("documents", "csv"),
        _ => return None,
    })
}
