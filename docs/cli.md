# CLI guide

Commands below use the release binary. Build it with `cargo build --release`, then run it from the repository root. Alternatively, use `cargo run --` in place of `target/release/ferrous_scrape`.

## Installation

For a per-user installation

```sh
cargo install --path . --locked --bin ferrous_scrape
ferrous_scrape --help
```

Ensure `~/.cargo/bin` is on your PATH. Remove the Cargo installation with `cargo uninstall --bin ferrous_scrape ferrous_scrape`.

For a system-wide Linux or macOS installation, build first, then run

```sh
sudo install -m 755 target/release/ferrous_scrape /usr/local/bin/ferrous_scrape
```

Remove that installation with `sudo rm /usr/local/bin/ferrous_scrape`.

## Fetch and crawl

```sh
target/release/ferrous_scrape https://example.com/ > page.html
target/release/ferrous_scrape scrape --url https://example.com/ --max-depth 1 --max-pages 20 > records.ndjson
target/release/ferrous_scrape scrape --config examples/config.yaml --format csv --output records.csv
```

The raw URL command writes the response body to stdout. It does not follow redirects or apply crawl scope, robots or public-destination checks. Use `scrape` for guarded requests.

Seed URLs establish permitted origins. Depth zero fetches seeds only. The page limit counts scheduled targets. Records go to stdout unless `--output` names a file. Diagnostics go to stderr.

Exit code 0 indicates success or a closed output pipe. Code 1 indicates a configuration or application error. Code 2 indicates failed or denied crawl targets. Successful records may still be present after a partial failure.

## Resume a crawl

```sh
target/release/ferrous_scrape scrape --config examples/config.yaml --output records.ndjson --checkpoint crawl-checkpoint.json
target/release/ferrous_scrape scrape --config examples/config.yaml --output records.ndjson --resume crawl-checkpoint.json
```

Checkpoints require NDJSON and a file output. A new checkpoint must not already exist. Resume with the original output, seeds, scope, extraction and processing settings. The CLI checks the output path, file identity where available and committed length before appending.

Checkpoints are saved every 100 events and at completion. Use `--checkpoint-every 1` to save after each event. Ctrl+C saves the configured checkpoint and exits with status 130. Without a checkpoint, pending work is discarded.

A crash can leave output ahead of the last checkpoint. Resume stops on a length mismatch. Reconcile the file and checkpoint manually before continuing. Same-length edits are not detected. Store checkpoints securely because they contain URLs. Legacy unbound checkpoints and version 1 crawl state require manual reconciliation and a new crawl.

Redirected pages are emitted once per normalized final URL. Distinct query strings remain separate. Duplicate responses count as skipped targets.

## Download media

```sh
target/release/ferrous_scrape media --url https://example.com/ --output-dir media-output --max-pages 10
target/release/ferrous_scrape media --url https://example.com/ --output-dir media-output --max-pages 10 --resume
```

Use `--asset-origin` for additional asset origins and `--document-extension pdf` to discover linked PDFs. Run `ferrous_scrape media --help` for limits. Only download content you are authorized to access.

Files are stored by type and SHA-256 hash. Each outcome is synced to `manifest.ndjson`. Ctrl+C cancels active downloads and exits with status 130. Resume verifies completed files, skips their URLs and retries failures. A torn final line is discarded. Resume accepts manifests up to 64 MiB and does not check remote changes to verified URLs.

A crash can leave partial or unrecorded finalized files. Partial files are never treated as complete. An unrecorded file may be downloaded again and reused by hash. Secure media storage requires Unix. Browser scrolling is deferred.

## Export HTML as TXT or EPUB

```sh
target/release/ferrous_scrape extract --input page.html --format txt --output chapter.txt
target/release/ferrous_scrape extract --input page.html --selector '#chapter' --format epub --output chapter.epub
```

Omit `--selector` for best-effort content detection. The selected container is reported on stderr. A selector must match exactly one element. Input must be UTF-8 HTML up to 32 MiB. TXT preserves paragraph and heading breaks. EPUB contains one chapter and a table of contents, with basic formatting and no external resources.

Pipe HTML directly without saving an intermediate file

```sh
target/release/ferrous_scrape https://example.org/chapter | \
  target/release/ferrous_scrape extract --input - --selector '#chapter' --format epub --title "Chapter 1" --output chapter.epub
```

The raw fetch has the limitations described above. In Bash, use `set -o pipefail` to detect failed fetches. Output defaults to the input name with a new extension, or stdout for stdin. Use `--output -` for stdout and `--force` to replace an existing file.

## Configuration

See [examples/config.yaml](../examples/config.yaml) for all settings. CLI options override corresponding YAML values. Unknown fields are rejected.

The `scope` section controls paths, redirect origins, depth, page limits and private destinations. Enable `allow_private` only for trusted local sites. The `crawler` section controls timeouts, pacing, concurrency and retries. Robots and redirect checks apply to guarded requests.

Selectors under `extraction.selectors` accept `selector`, optional `attribute` and optional `multiple`. Without an attribute, text is extracted. Missing single values become null; multiple matches become arrays. Automatic extraction adds headings, tables and metadata.

The `processing` section controls whitespace and empty values. The `output` section selects JSON, NDJSON or CSV, a path and CSV columns. CSV always begins with source URL and title and serializes nested values as JSON.
