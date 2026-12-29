# Ferrous Scrape

A Rust CLI and library for crawling static websites, extracting structured data and exporting readable documents.

## Features

- Guarded crawling with scope, robots and redirect checks
- CSS selectors and JSON, NDJSON or CSV output
- TXT and EPUB export from HTML files or pipes
- Media downloads and resumable crawls
- HTTP and JSON-lines interfaces for AI clients

## Quick start

Requires a recent stable Rust toolchain with Cargo.

```sh
cargo build --release
target/release/ferrous_scrape --help
target/release/ferrous_scrape scrape --url https://example.com/ --max-depth 0
```

The crawler reads static HTML. JavaScript rendering and sign-in are unsupported.

## Common commands

```sh
# Crawl and export records
target/release/ferrous_scrape scrape --url https://example.com/ --max-pages 10 --format json

# Export saved HTML to EPUB
target/release/ferrous_scrape extract --input page.html --format epub --output chapter.epub

# Extract text from a pipe
target/release/ferrous_scrape https://example.org/chapter | \
  target/release/ferrous_scrape extract --input - --selector '#chapter' --format txt --output chapter.txt
```

The raw URL command used in the pipe does not apply crawl policy checks. Use `scrape` for guarded requests.

## Ferrous Search skill

Install the CLI and copy the [skill](skill/ferrous-search/SKILL.md) into your Codex skills directory from the repository root.

```sh
cargo install --path . --locked --bin ferrous_scrape
mkdir -p "${CODEX_HOME:-$HOME/.codex}/skills"
cp -R skill/ferrous-search "${CODEX_HOME:-$HOME/.codex}/skills/"
```

Ensure `~/.cargo/bin` is on your PATH. Invoke `$ferrous-search` to research public pages and compile sourced findings. Discovery requires starting URLs or an available search tool.

## Documentation

- [CLI guide](docs/cli.md) covers installation, configuration, media, exports and recovery.
- [HTTP and AI interfaces](docs/adapters.md) covers request formats and service limits.
- [Rust library](docs/library.md) includes extraction and crawling guidance.

## Development

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

Integration tests bind loopback sockets.
