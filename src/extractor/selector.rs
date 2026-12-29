use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{error::Error, fmt, sync::LazyLock};

static TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("title").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSelector {
    pub selector: String,
    /// None extracts text. A name extracts that HTML attribute.
    #[serde(default)]
    pub attribute: Option<String>,
    #[serde(default)]
    pub multiple: bool,
}

#[derive(Debug)]
pub struct SelectorError {
    pub field: String,
    pub reason: String,
}

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid extraction field {}: {}",
            self.field, self.reason
        )
    }
}
impl Error for SelectorError {}

pub(super) fn text(element: ElementRef<'_>) -> String {
    element
        .text()
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn title(document: &Html) -> Option<String> {
    document
        .select(&TITLE)
        .map(text)
        .find(|value| !value.is_empty())
}

pub(super) struct CompiledField {
    pub name: String,
    selector: Selector,
    attribute: Option<String>,
    multiple: bool,
}

impl CompiledField {
    pub fn new(name: &str, field: &FieldSelector) -> Result<Self, SelectorError> {
        let selector = Selector::parse(&field.selector).map_err(|error| SelectorError {
            field: name.to_owned(),
            reason: format!("{error:?}"),
        })?;
        Ok(Self {
            name: name.to_owned(),
            selector,
            attribute: field.attribute.clone(),
            multiple: field.multiple,
        })
    }

    pub fn extract(&self, document: &Html) -> Value {
        let mut values = document
            .select(&self.selector)
            .map(|element| match &self.attribute {
                Some(attribute) => element.attr(attribute).map(str::to_owned),
                None => Some(text(element)),
            });
        if self.multiple {
            json!(values.flatten().collect::<Vec<_>>())
        } else {
            values
                .next()
                .flatten()
                .map(Value::String)
                .unwrap_or(Value::Null)
        }
    }
}
