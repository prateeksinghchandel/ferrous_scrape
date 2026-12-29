//! CLI for exporting a saved HTML document.

use crate::cli_checkpoint::same_file;
use ferrous_scrape::document_export;
use std::{
    error::Error,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::PathBuf,
};

const HELP: &str = r##"Usage: ferrous_scrape extract --input FILE|- [options]
  --input FILE|-      UTF-8 HTML file or standard input
  --selector CSS      Select exactly one HTML container
  --format txt|epub   Output format, default txt
  --output FILE|-     Destination, default input with new extension or stdout for stdin
  --title TITLE       Override the EPUB title
  --force             Replace an existing output file
  --help              Show this help

Examples
  ferrous_scrape extract --input page.html --format txt --output chapter.txt
  ferrous_scrape extract --input page.html --selector '#chapter' --format epub --output chapter.epub
  ferrous_scrape https://example.org/chapter | \
    ferrous_scrape extract --input - --selector 'article' --format epub --output chapter.epub
  ferrous_scrape https://example.org/chapter | \
    ferrous_scrape extract --input - --format txt --output chapter.txt

Omit --selector for best-effort automatic detection. Diagnostics go to stderr.
The raw URL command does not apply crawl policy checks."##;
const MAX_INPUT: u64 = 32 * 1024 * 1024;

pub fn run(mut args: impl Iterator<Item = String>) -> Result<i32, Box<dyn Error>> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut selector = None;
    let mut title = None;
    let mut format = String::from("txt");
    let mut force = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(0);
            }
            "--force" => {
                force = true;
                continue;
            }
            "--input" | "--output" | "--selector" | "--title" | "--format" => {}
            _ => return Err(format!("unknown option {arg}\n{HELP}").into()),
        }
        let value = args
            .next()
            .ok_or_else(|| format!("missing value for {arg}"))?;
        match arg.as_str() {
            "--input" => input = Some(value.into()),
            "--output" => output = Some(value.into()),
            "--selector" => selector = Some(value),
            "--title" => title = Some(value),
            "--format" => format = value,
            _ => unreachable!(),
        }
    }
    if !matches!(format.as_str(), "txt" | "epub") {
        return Err("format must be txt or epub".into());
    }
    let input = input.ok_or("--input is required")?;
    let stdin = input == std::path::Path::new("-");
    let output = output.unwrap_or_else(|| {
        if stdin {
            PathBuf::from("-")
        } else {
            input.with_extension(&format)
        }
    });
    if !stdin
        && output != std::path::Path::new("-")
        && output.exists()
        && same_file(&input, &output)?
    {
        return Err("input and output must be different files".into());
    }
    let mut html = String::new();
    if stdin {
        io::stdin()
            .lock()
            .take(MAX_INPUT + 1)
            .read_to_string(&mut html)?;
    } else {
        File::open(&input)?
            .take(MAX_INPUT + 1)
            .read_to_string(&mut html)?;
    }
    if html.len() as u64 > MAX_INPUT {
        return Err("HTML input exceeds 32 MiB".into());
    }
    let chapter = document_export::extract(&html, selector.as_deref(), title.as_deref())?;
    eprintln!(
        "{} container: {}",
        if chapter.automatic {
            "Automatically selected"
        } else {
            "Selected"
        },
        chapter.container
    );
    if chapter.automatic {
        eprintln!(
            "Automatic selection is best effort. Use --selector to choose a specific container."
        );
    }
    let bytes = if format == "epub" {
        chapter.epub()?
    } else {
        format!("{}\n", chapter.text).into_bytes()
    };
    if output == std::path::Path::new("-") {
        io::stdout().lock().write_all(&bytes)?;
    } else {
        let mut options = OpenOptions::new();
        options.write(true);
        if force {
            options.create(true).truncate(true);
        } else {
            options.create_new(true);
        }
        let mut file = options.open(output)?;
        file.write_all(&bytes)?;
        file.flush()?;
    }
    Ok(0)
}
