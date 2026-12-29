use ferrous_scrape::{
    exporter::{ExportError, OutputFormat, RecordWriter},
    extractor::PageRecord,
    processor::normalize::{ProcessingOptions, normalize},
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{self, Write},
};

fn record() -> PageRecord {
    PageRecord {
        source_url: "https://example.com/".into(),
        title: Some(" Example  title ".into()),
        fields: BTreeMap::from([
            ("name".into(), json!(" Ada, \"Lee\"\n Smith ")),
            ("nested".into(), json!([{"value": "  a   b "}, null])),
        ]),
    }
}

#[test]
fn normalization_preserves_source_and_handles_nested_values() {
    let result = normalize(
        record(),
        &ProcessingOptions {
            normalize_whitespace: true,
            remove_empty_values: true,
        },
    );
    assert_eq!(result.source_url, "https://example.com/");
    assert_eq!(result.title.as_deref(), Some("Example title"));
    assert_eq!(result.fields["nested"], json!([{"value": "a b"}]));
}

#[test]
fn writes_json_and_ndjson_incrementally() {
    for format in [OutputFormat::Json, OutputFormat::Ndjson] {
        let mut writer = RecordWriter::new(Vec::new(), format, vec![]).unwrap();
        writer.write_record(&record()).unwrap();
        writer.write_record(&record()).unwrap();
        let bytes = writer.finish().unwrap();
        let text = String::from_utf8(bytes).unwrap();
        if format == OutputFormat::Json {
            let values: serde_json::Value = serde_json::from_str(&text).unwrap();
            assert_eq!(values.as_array().unwrap().len(), 2);
        } else {
            assert_eq!(text.lines().count(), 2);
            for line in text.lines() {
                serde_json::from_str::<serde_json::Value>(line).unwrap();
            }
        }
    }
}

#[test]
fn csv_escapes_fields_and_encodes_nested_values() {
    let mut writer = RecordWriter::new(
        Vec::new(),
        OutputFormat::Csv,
        vec!["name".into(), "nested".into(), "missing".into()],
    )
    .unwrap();
    writer.write_record(&record()).unwrap();
    let bytes = writer.finish().unwrap();
    let mut csv = csv::Reader::from_reader(bytes.as_slice());
    assert_eq!(
        csv.headers().unwrap(),
        &csv::StringRecord::from(vec!["source_url", "title", "name", "nested", "missing"])
    );
    let row = csv.records().next().unwrap().unwrap();
    assert_eq!(&row[2], " Ada, \"Lee\"\n Smith ");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&row[3]).unwrap(),
        record().fields["nested"]
    );
    assert_eq!(&row[4], "");
    assert!(matches!(
        RecordWriter::new(Vec::new(), OutputFormat::Csv, vec!["title".into()]),
        Err(ExportError::InvalidColumns)
    ));
}

struct FailingWriter;
impl Write for FailingWriter {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::other("fixture failure"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn propagates_write_errors() {
    let mut writer = RecordWriter::new(FailingWriter, OutputFormat::Ndjson, vec![]).unwrap();
    assert!(writer.write_record(&record()).is_err());
}
