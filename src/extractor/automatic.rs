use super::{metadata::extract_metadata, selector::text, tables::extract_tables};
use scraper::{Html, Selector};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::LazyLock;

static HEADINGS: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("h1, h2, h3, h4, h5, h6").unwrap());

pub(super) fn collect(document: &Html, source_url: &str, fields: &mut BTreeMap<String, Value>) {
    let headings: Vec<_> = document.select(&HEADINGS).map(|element| {
        json!({ "level": element.value().name()[1..].parse::<u8>().unwrap_or(0), "text": text(element) })
    }).collect();
    fields.insert("headings".into(), json!(headings));
    fields.insert("tables".into(), json!(extract_tables(document)));
    fields.insert(
        "metadata".into(),
        json!(extract_metadata(document, source_url)),
    );
}
