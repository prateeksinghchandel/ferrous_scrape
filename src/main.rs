mod cli_checkpoint;
mod document_cli;

use ferrous_scrape::{
    config::AppConfig,
    crawler::{
        crawl::{CrawlEvent, Crawler},
        fetcher::load_text,
    },
    exporter::{ExportError, OutputFormat, RecordWriter},
    extractor::Extractor,
    processor::normalize::normalize,
};
use std::{
    error::Error,
    fs::{self, File, OpenOptions},
    io::{self, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

const USAGE: &str = "Usage:
  ferrous_scrape <URL>                         Fetch raw text
  ferrous_scrape scrape [options]               Crawl and export records
  ferrous_scrape media [options]                Download discovered media
  ferrous_scrape extract [options]              Export local HTML as TXT or EPUB
  ferrous_scrape tool                           Serve JSON-lines retrieval calls
  ferrous_scrape tool-schema                    Print the retrieval tool schema

Example
  ferrous_scrape extract --input page.html --selector 'article' --format txt
  ferrous_scrape extract --help                 Show export and pipe examples

Options for scrape:
  --config FILE       YAML configuration
  --url URL           Seed URL, repeatable; overrides configured seeds
  --format FORMAT     json, ndjson or csv
  --max-depth N       Maximum link depth
  --max-pages N       Maximum scheduled pages
  --output FILE       Output file, or - for stdout
  --allow-private     Permit trusted private/local destinations
  --concurrency N     Maximum simultaneous page requests
  --checkpoint FILE   Save progress to a new checkpoint (NDJSON only)
  --resume FILE       Resume and update an existing checkpoint (NDJSON only)
  --checkpoint-every N  Save every N events, default 100
  --help              Show this help";

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[tokio::main]
async fn main() {
    match run().await {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

async fn run() -> Result<i32> {
    let mut args = std::env::args().skip(1);
    let Some(command) = args.next() else {
        return Err(USAGE.into());
    };
    if command == "--help" || command == "-h" {
        println!("{USAGE}");
        return Ok(0);
    }
    if command == "media" {
        return ferrous_scrape::media::cli::run(args).await;
    }
    if command == "extract" {
        return document_cli::run(args);
    }
    if command == "tool" {
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        ferrous_scrape::tool::serve().await?;
        return Ok(0);
    }
    if command == "tool-schema" {
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&ferrous_scrape::tool::schema())?
        );
        return Ok(0);
    }
    if command != "scrape" {
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        let page = load_text(&command).await?;
        return match io::stdout().lock().write_all(page.body.as_bytes()) {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(0),
            result => {
                result?;
                Ok(0)
            }
        };
    }

    let mut config_path = None;
    let mut urls = Vec::new();
    let mut format = None;
    let mut depth = None;
    let mut pages = None;
    let mut output = None;
    let mut allow_private = false;
    let mut concurrency = None;
    let mut checkpoint: Option<String> = None;
    let mut resume: Option<String> = None;
    let mut checkpoint_every = 100usize;
    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("{USAGE}");
            return Ok(0);
        }
        if arg == "--allow-private" {
            allow_private = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {arg}"))?;
        match arg.as_str() {
            "--config" => config_path = Some(value),
            "--url" => urls.push(value),
            "--format" => {
                format = Some(match value.as_str() {
                    "json" => OutputFormat::Json,
                    "ndjson" => OutputFormat::Ndjson,
                    "csv" => OutputFormat::Csv,
                    _ => return Err("format must be json, ndjson or csv".into()),
                })
            }
            "--max-depth" => depth = Some(value.parse::<u32>()?),
            "--max-pages" => pages = Some(value.parse::<usize>()?),
            "--output" => output = Some(value),
            "--concurrency" => concurrency = Some(value.parse::<usize>()?),
            "--checkpoint" => checkpoint = Some(value),
            "--resume" => resume = Some(value),
            "--checkpoint-every" => {
                checkpoint_every = value.parse()?;
                if checkpoint_every == 0 {
                    return Err("checkpoint interval must be positive".into());
                }
            }
            _ => return Err(format!("unknown option {arg}\n{USAGE}").into()),
        }
    }
    let mut config = match config_path {
        Some(path) => AppConfig::from_yaml(BufReader::new(File::open(path)?))?,
        None => AppConfig::default(),
    };
    if !urls.is_empty() {
        config.start_urls = urls;
    }
    if let Some(value) = format {
        config.output.format = value;
    }
    if let Some(value) = depth {
        config.scope.max_depth = value;
    }
    if let Some(value) = pages {
        config.scope.max_pages = value;
    }
    if let Some(value) = output {
        config.output.path = Some(value);
    }
    if allow_private {
        config.scope.allow_private = true;
    }
    if let Some(value) = concurrency {
        config.crawler.concurrency = value;
    }
    if checkpoint.is_some() && resume.is_some() {
        return Err("use either --checkpoint or --resume".into());
    }
    let checkpoint_path = checkpoint.as_ref().or(resume.as_ref()).map(PathBuf::from);
    if checkpoint_path.is_some() && config.output.format != OutputFormat::Ndjson {
        return Err("checkpoints require NDJSON output".into());
    }
    let output_path = config
        .output
        .path
        .as_deref()
        .filter(|path| *path != "-")
        .map(Path::new);
    if checkpoint_path.is_some() && output_path.is_none() {
        return Err("checkpointing requires a file output; specify --output FILE".into());
    }
    if let (Some(path), Some(output)) = (&checkpoint_path, output_path)
        && (normalized_path(path)? == normalized_path(output)?
            || (path.exists() && output.exists() && cli_checkpoint::same_file(path, output)?))
    {
        return Err("checkpoint and output must be different files".into());
    }

    let validated = config.validate()?;
    let extractor = Extractor::new(&config.extraction)?;
    let settings = serde_json::to_value((&config.extraction, &config.processing))?;
    let saved = resume
        .as_deref()
        .map(|path| cli_checkpoint::load(Path::new(path)))
        .transpose()?;
    let resumed_output = if let Some(saved) = &saved {
        Some(cli_checkpoint::CheckpointOutput::resume(
            output_path.expect("validated file output"),
            saved,
            &settings,
        )?)
    } else {
        None
    };
    let mut crawler = if let Some(saved) = saved {
        Crawler::resume(
            saved.crawl,
            &validated.seeds,
            validated.scope,
            validated.fetch,
            validated.delay,
            validated.runtime,
        )?
    } else {
        Crawler::with_runtime(
            &validated.seeds,
            validated.scope,
            validated.fetch,
            validated.delay,
            validated.runtime,
        )?
    };
    let mut columns = config.output.columns.clone();
    if columns.is_empty() {
        if config.extraction.automatic {
            columns.extend(["headings".into(), "tables".into(), "metadata".into()]);
        }
        columns.extend(config.extraction.selectors.keys().cloned());
    }
    RecordWriter::new(io::sink(), config.output.format, columns.clone())?;

    // Reserve the checkpoint before opening or truncating the output.
    let mut reserved = checkpoint
        .as_deref()
        .map(|path| OpenOptions::new().write(true).create_new(true).open(path))
        .transpose()?;
    let setup = (|| -> Result<(Option<cli_checkpoint::CheckpointOutput>, Box<dyn Write>)> {
        let bound = if checkpoint.is_some() {
            Some(cli_checkpoint::CheckpointOutput::create(
                output_path.expect("validated file output"),
            )?)
        } else {
            resumed_output
        };
        let destination: Box<dyn Write> = match &bound {
            Some(output) => Box::new(BufWriter::new(output.file.try_clone()?)),
            None => match output_path {
                None => Box::new(io::stdout()),
                Some(path) => Box::new(BufWriter::new(File::create(path)?)),
            },
        };
        if let Some(file) = reserved.as_mut() {
            let snapshot = bound
                .as_ref()
                .expect("checkpoint output")
                .snapshot(&crawler, &settings)?;
            serde_json::to_writer(&mut *file, &snapshot)?;
            file.sync_all()?;
        }
        Ok((bound, destination))
    })();
    drop(reserved);
    let (bound_output, destination) = match setup {
        Ok(setup) => setup,
        Err(error) => {
            if let Some(path) = &checkpoint {
                let _ = fs::remove_file(path);
            }
            return Err(error);
        }
    };
    let mut writer = RecordWriter::new(destination, config.output.format, columns)?;
    let stdout_output = output_path.is_none();
    let mut events_since_checkpoint = 0usize;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    let mut interrupted = false;
    loop {
        let next = tokio::select! {
            biased;
            signal = &mut interrupt => {
                signal?;
                interrupted = true;
                crawler.cancellation_handle().cancel();
                let _ = crawler.next_event().await;
                break;
            }
            next = crawler.next_event_with(|page, document| extractor.extract_document(document, &page.final_address)) => next,
        };
        let Some((event, record)) = next else { break };
        match event {
            CrawlEvent::Page { .. } => {
                let record = record.expect("successful pages are extracted");
                let record = normalize(record, &config.processing);
                if let Err(error) = writer.write_record(&record).and_then(|()| {
                    if config.output.format == OutputFormat::Ndjson && stdout_output {
                        writer.flush()
                    } else {
                        Ok(())
                    }
                }) {
                    if error.is_broken_pipe() {
                        return Ok(0);
                    }
                    return Err(error.into());
                }
            }
            CrawlEvent::Failure { target, error } => eprintln!("{}: {error}", target.url),
            CrawlEvent::Skipped { .. } => {}
        }
        if let Some(path) = &checkpoint_path {
            events_since_checkpoint += 1;
            if events_since_checkpoint >= checkpoint_every {
                writer.flush()?;
                let snapshot = bound_output
                    .as_ref()
                    .expect("checkpoint output")
                    .snapshot(&crawler, &settings)?;
                save_checkpoint(path, &snapshot)?;
                events_since_checkpoint = 0;
            }
        }
    }
    if let Some(path) = &checkpoint_path
        && (events_since_checkpoint > 0 || interrupted)
    {
        writer.flush()?;
        let snapshot = bound_output
            .as_ref()
            .expect("checkpoint output")
            .snapshot(&crawler, &settings)?;
        save_checkpoint(path, &snapshot)?;
    }
    if let Err(error) = writer.finish() {
        if ExportError::is_broken_pipe(&error) {
            return Ok(0);
        }
        return Err(error.into());
    }
    let summary = crawler.summary();
    eprintln!(
        "scheduled={} attempted={} fetched={} failed={} skipped={} stop={:?}",
        summary.scheduled,
        summary.attempted,
        summary.fetched,
        summary.failed,
        summary.skipped,
        summary.stop_reason
    );
    Ok(if interrupted {
        130
    } else if summary.failed > 0 {
        2
    } else {
        0
    })
}

fn normalized_path(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    if absolute.exists() {
        return Ok(absolute.canonicalize()?);
    }
    let parent = absolute
        .parent()
        .ok_or("path has no parent")?
        .canonicalize()?;
    Ok(parent.join(absolute.file_name().ok_or("path has no file name")?))
}

fn save_checkpoint(path: &Path, checkpoint: &cli_checkpoint::CliCheckpoint) -> Result<()> {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp-{}", std::process::id()));
    let temporary = PathBuf::from(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| -> Result<()> {
        serde_json::to_writer(&mut file, checkpoint)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
