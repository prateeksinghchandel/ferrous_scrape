use ferrous_scrape::extractor::{ExtractionConfig, Extractor, FieldSelector};
use serde_json::json;
use std::collections::BTreeMap;

#[test]
fn extracts_selectors_metadata_headings_and_tables() {
    let config = ExtractionConfig {
        automatic: true,
        selectors: BTreeMap::from([
            (
                "names".into(),
                FieldSelector {
                    selector: "h2".into(),
                    attribute: None,
                    multiple: true,
                },
            ),
            (
                "email".into(),
                FieldSelector {
                    selector: "a.email".into(),
                    attribute: Some("href".into()),
                    multiple: false,
                },
            ),
            (
                "missing".into(),
                FieldSelector {
                    selector: ".absent".into(),
                    attribute: None,
                    multiple: false,
                },
            ),
        ]),
    };
    let extractor = Extractor::new(&config).unwrap();
    let record = extractor.extract(
        r#"<title> Faculty </title><meta name="description" content="People">
           <link rel="canonical" href="/faculty"><h2>Ada <b>Lee</b></h2><h2>Sam</h2>
           <a class="email" href="mailto:a@example.com">Email</a>
           <table><tr><th>Name</th><th>Area</th></tr><tr><td>Ada</td><td>Math</td></tr></table>"#,
        "https://example.com/start",
    );
    assert_eq!(record.source_url, "https://example.com/start");
    assert_eq!(record.title.as_deref(), Some("Faculty"));
    assert_eq!(record.fields["names"], json!(["Ada Lee", "Sam"]));
    assert_eq!(record.fields["email"], json!("mailto:a@example.com"));
    assert_eq!(record.fields["missing"], json!(null));
    assert_eq!(
        record.fields["headings"][0],
        json!({"level": 2, "text": "Ada Lee"})
    );
    assert_eq!(
        record.fields["tables"][0],
        json!({"headers": ["Name", "Area"], "rows": [["Ada", "Math"]]})
    );
    assert_eq!(
        record.fields["metadata"]["canonical_url"],
        json!("https://example.com/faculty")
    );
    assert_eq!(
        record.fields["metadata"]["tags"][0],
        json!({"name": "description", "content": "People"})
    );
}

#[test]
fn validates_selectors_and_reserved_names_before_use() {
    let mut config = ExtractionConfig {
        automatic: false,
        selectors: BTreeMap::new(),
    };
    config.selectors.insert(
        "bad".into(),
        FieldSelector {
            selector: "[".into(),
            attribute: None,
            multiple: false,
        },
    );
    assert_eq!(Extractor::new(&config).err().unwrap().field, "bad");
    config.selectors.clear();
    config.automatic = true;
    config.selectors.insert(
        "tables".into(),
        FieldSelector {
            selector: "p".into(),
            attribute: None,
            multiple: false,
        },
    );
    assert_eq!(Extractor::new(&config).err().unwrap().field, "tables");
}

#[test]
fn handles_missing_attributes_and_headerless_tables() {
    let config = ExtractionConfig {
        automatic: true,
        selectors: BTreeMap::from([(
            "links".into(),
            FieldSelector {
                selector: "a".into(),
                attribute: Some("href".into()),
                multiple: true,
            },
        )]),
    };
    let record = Extractor::new(&config).unwrap().extract(
        r#"<a>none</a><a href="/ok">ok</a><table><tr><td>value</td></tr></table>"#,
        "https://example.com/",
    );
    assert_eq!(record.fields["links"], json!(["/ok"]));
    assert_eq!(
        record.fields["tables"][0],
        json!({"headers": [], "rows": [["value"]]})
    );
}
