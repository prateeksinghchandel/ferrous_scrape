//! File-backed CLI checkpoint validation and persistence.

use ferrous_scrape::crawler::crawl::{CrawlCheckpoint, Crawler};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    error::Error,
    fs::{File, OpenOptions},
    io::BufReader,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct FileIdentity {
    device: u64,
    inode: u64,
}

fn identity(file: &File) -> std::io::Result<Option<FileIdentity>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = file.metadata()?;
        Ok(Some(FileIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        }))
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Ok(None)
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct OutputBinding {
    path: PathBuf,
    identity: Option<FileIdentity>,
    length: u64,
}

#[derive(Serialize, Deserialize)]
pub struct CliCheckpoint {
    version: u32,
    output: OutputBinding,
    settings: Value,
    pub crawl: CrawlCheckpoint,
}

pub struct CheckpointOutput {
    pub file: File,
    path: PathBuf,
}

fn nonblocking(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    let _ = options;
}

impl CheckpointOutput {
    pub fn create(path: &Path) -> Result<Self> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false);
        nonblocking(&mut options);
        let file = options.open(path)?;
        if !file.metadata()?.is_file() {
            return Err("checkpoint output must be a regular file".into());
        }
        let path = path.canonicalize()?;
        file.set_len(0)?;
        Ok(Self { file, path })
    }

    pub fn resume(path: &Path, saved: &CliCheckpoint, settings: &Value) -> Result<Self> {
        if saved.version != VERSION || &saved.settings != settings {
            return Err("checkpoint version or extraction settings differ; reconcile the output before starting a new crawl".into());
        }
        let canonical = path.canonicalize()?;
        if canonical != saved.output.path {
            return Err(
                "checkpoint output path differs; resume with the original output file".into(),
            );
        }
        let mut options = OpenOptions::new();
        options.append(true);
        nonblocking(&mut options);
        let file = options.open(&canonical)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || identity(&file)? != saved.output.identity {
            return Err("checkpoint output file identity differs; verify the original output before recovery".into());
        }
        if metadata.len() != saved.output.length {
            return Err("checkpoint output length differs; reconcile the output with the checkpoint before recovery".into());
        }
        Ok(Self {
            file,
            path: canonical,
        })
    }

    /// Call after flushing the record writer.
    pub fn snapshot(&self, crawler: &Crawler, settings: &Value) -> Result<CliCheckpoint> {
        self.file.sync_all()?;
        Ok(CliCheckpoint {
            version: VERSION,
            output: OutputBinding {
                path: self.path.clone(),
                identity: identity(&self.file)?,
                length: self.file.metadata()?.len(),
            },
            settings: settings.clone(),
            crawl: crawler.checkpoint(),
        })
    }
}

pub fn load(path: &Path) -> Result<CliCheckpoint> {
    let value: Value = serde_json::from_reader(BufReader::new(File::open(path)?))?;
    if value.get("output").is_none() || value.get("settings").is_none() {
        return Err("legacy checkpoint has no output binding; reconcile its records manually and start a new crawl".into());
    }
    let checkpoint: CliCheckpoint = serde_json::from_value(value)?;
    if checkpoint.version != VERSION {
        return Err(
            "unsupported checkpoint version; reconcile its records before starting a new crawl"
                .into(),
        );
    }
    Ok(checkpoint)
}

/// Detect hard links as well as equivalent paths before opening output.
pub fn same_file(first: &Path, second: &Path) -> Result<bool> {
    if first.canonicalize()? == second.canonicalize()? {
        return Ok(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let a = std::fs::metadata(first)?;
        let b = std::fs::metadata(second)?;
        Ok(a.dev() == b.dev() && a.ino() == b.ino())
    }
    #[cfg(not(unix))]
    Ok(false)
}
