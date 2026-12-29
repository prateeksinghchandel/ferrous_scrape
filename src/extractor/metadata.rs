use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use url::Url;

static TAGS: LazyLock<Selector> = LazyLock::new(|| Selector::parse("meta[content]").unwrap());
static CANONICAL: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("link[rel][href]").unwrap());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MetaTag {
    pub name: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Metadata {
    pub canonical_url: Option<String>,
    pub tags: Vec<MetaTag>,
}

pub fn extract_metadata(document: &Html, source_url: &str) -> Metadata {
    let tags = document
        .select(&TAGS)
        .filter_map(|element| {
            let name = element
                .attr("name")
                .or_else(|| element.attr("property"))
                .or_else(|| element.attr("http-equiv"))?;
            Some(MetaTag {
                name: name.into(),
                content: element.attr("content")?.into(),
            })
        })
        .collect();
    let canonical_url = Url::parse(source_url).ok().and_then(|base| {
        document
            .select(&CANONICAL)
            .find(|element| {
                element.attr("rel").is_some_and(|rel| {
                    rel.split_whitespace()
                        .any(|part| part.eq_ignore_ascii_case("canonical"))
                })
            })
            .and_then(|element| base.join(element.attr("href")?).ok())
            .map(|url| url.to_string())
    });
    Metadata {
        canonical_url,
        tags,
    }
}
