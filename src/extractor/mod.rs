//! Deterministic extraction from supplied HTML.

pub mod automatic;
pub mod metadata;
pub mod selector;
pub mod tables;

use scraper::Html;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub use selector::{FieldSelector, SelectorError};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PageRecord {
    pub source_url: String,
    pub title: Option<String>,
    pub fields: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractionConfig {
    pub automatic: bool,
    pub selectors: BTreeMap<String, FieldSelector>,
}

impl Default for ExtractionConfig {
    fn default() -> Self {
        Self {
            automatic: true,
            selectors: BTreeMap::new(),
        }
    }
}

pub struct Extractor {
    selectors: Vec<selector::CompiledField>,
    automatic: bool,
}

impl Extractor {
    pub fn new(config: &ExtractionConfig) -> Result<Self, SelectorError> {
        let mut selectors = Vec::new();
        for (name, field) in &config.selectors {
            if config.automatic && matches!(name.as_str(), "headings" | "tables" | "metadata") {
                return Err(SelectorError {
                    field: name.clone(),
                    reason: "reserved automatic field name".into(),
                });
            }
            selectors.push(selector::CompiledField::new(name, field)?);
        }
        Ok(Self {
            selectors,
            automatic: config.automatic,
        })
    }

    pub fn extract(&self, html: &str, source_url: &str) -> PageRecord {
        self.extract_document(&Html::parse_document(html), source_url)
    }

    /// Extract fields from a document shared with other page processing stages.
    pub fn extract_document(&self, document: &Html, source_url: &str) -> PageRecord {
        let title = selector::title(document);
        let mut fields = BTreeMap::new();
        if self.automatic {
            automatic::collect(document, source_url, &mut fields);
        }
        for field in &self.selectors {
            fields.insert(field.name.clone(), field.extract(document));
        }
        PageRecord {
            source_url: source_url.to_owned(),
            title,
            fields,
        }
    }
}
