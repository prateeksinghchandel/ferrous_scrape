mod common;

use ferrous_scrape::config::AppConfig;
use std::process::Command;

#[test]
fn config_validates_and_rejects_unknown_fields() {
    let config = AppConfig::from_yaml(
        b"start_urls: [https://example.com/]\nscope: {max_pages: 3}\n".as_slice(),
    )
    .unwrap();
    assert!(config.validate().is_ok());
    assert!(AppConfig::from_yaml(b"unknown: true".as_slice()).is_err());
    assert!(AppConfig::default().validate().is_err());
    let invalid = AppConfig::from_yaml(
        b"start_urls: [https://example.com/]\nscope: {max_pages: 0}".as_slice(),
    )
    .unwrap();
    assert!(invalid.validate().is_err());
    let example =
        AppConfig::from_yaml(include_bytes!("../examples/config.yaml").as_slice()).unwrap();
    assert!(example.validate().is_ok());
    assert!(ferrous_scrape::extractor::Extractor::new(&example.extraction).is_ok());
}

#[test]
fn rejects_zero_checkpoint_interval() {
    let output = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
        .args(["scrape", "--checkpoint-every", "0"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interval must be positive"));
}

#[test]
fn cli_streams_records_without_diagnostics_on_stdout() {
    let site = common::linked_site();
    let output = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
        .args([
            "scrape",
            "--url",
            site.base.as_str(),
            "--allow-private",
            "--max-depth",
            "0",
            "--format",
            "ndjson",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let record: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(record["title"], "Home");
    assert!(String::from_utf8_lossy(&output.stderr).contains("attempted=1"));
}

#[test]
fn cli_writes_csv_and_reports_partial_failures() {
    let site = common::linked_site();
    let output = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
        .args([
            "scrape",
            "--url",
            site.base.as_str(),
            "--allow-private",
            "--format",
            "csv",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("source_url,title,"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("failed=2"));
}
