use crate::extractor::PageRecord;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProcessingOptions {
    pub normalize_whitespace: bool,
    pub remove_empty_values: bool,
}

impl Default for ProcessingOptions {
    fn default() -> Self {
        Self {
            normalize_whitespace: true,
            remove_empty_values: false,
        }
    }
}

/// Normalize extracted fields while retaining source provenance.
pub fn normalize(mut record: PageRecord, options: &ProcessingOptions) -> PageRecord {
    if !options.normalize_whitespace && !options.remove_empty_values {
        return record;
    }
    if options.normalize_whitespace {
        record.title = record.title.map(|title| whitespace(&title));
    }
    for value in record.fields.values_mut() {
        normalize_value(value, options);
    }
    if options.remove_empty_values {
        record.fields.retain(|_, value| !empty(value));
    }
    record
}

fn whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(value) => value.is_empty(),
        Value::Array(values) => values.is_empty(),
        Value::Object(values) => values.is_empty(),
        _ => false,
    }
}

fn normalize_value(value: &mut Value, options: &ProcessingOptions) {
    match value {
        Value::String(text) if options.normalize_whitespace => {
            // Extraction already normalizes most text. Keep its allocation when
            // the value is in canonical whitespace form.
            if !text.is_empty() && !text.split_whitespace().eq(text.split(' ')) {
                *text = whitespace(text);
            }
        }
        Value::Array(values) => {
            for value in values.iter_mut() {
                normalize_value(value, options);
            }
            if options.remove_empty_values {
                values.retain(|value| !empty(value));
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                normalize_value(value, options);
            }
            if options.remove_empty_values {
                values.retain(|_, value| !empty(value));
            }
        }
        _ => {}
    }
}
