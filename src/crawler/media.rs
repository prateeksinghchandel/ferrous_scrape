//! Discover direct media references in static HTML without network access.

use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::LazyLock};
use url::Url;

static MEDIA: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("img, source, video, audio, a[href]").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaKind {
    Image,
    Video,
    Audio,
    Source,
    Document,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaDiscovery {
    pub url: Url,
    pub source_page: Url,
    pub kind: MediaKind,
}

// Split URL tokens and skip descriptors. Data URLs can contain commas and
// are ignored as a whole so their payload is never resolved as a web URL.
fn srcset_urls(mut value: &str) -> Vec<&str> {
    let mut urls = Vec::new();
    loop {
        value = value.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if value.is_empty() {
            break;
        }
        let end = value.find(char::is_whitespace).unwrap_or(value.len());
        let token = &value[..end];
        value = &value[end..];
        let ended_with_comma = token.ends_with(',');
        if !token.to_ascii_lowercase().starts_with("data:") {
            urls.extend(token.split(',').filter(|part| !part.is_empty()));
        }
        if !ended_with_comma {
            value = match value.find(',') {
                Some(comma) => &value[comma + 1..],
                None => "",
            };
        }
    }
    urls
}

/// Resolve direct references against the HTML base. Document extensions are
/// opt-in, without leading dots. Fragments do not identify distinct assets.
pub fn discover_media(
    document: &Html,
    base: &Url,
    source_page: &Url,
    document_extensions: &[String],
) -> Vec<MediaDiscovery> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for element in document.select(&MEDIA) {
        let name = element.value().name();
        let kind = match name {
            "img" => MediaKind::Image,
            "video" => MediaKind::Video,
            "audio" => MediaKind::Audio,
            "source" => MediaKind::Source,
            _ => MediaKind::Document,
        };
        let attributes: &[&str] = match name {
            "img" | "source" => &["src", "data-src", "data-original", "srcset", "data-srcset"],
            "video" => &["src", "data-src", "poster"],
            "audio" => &["src", "data-src"],
            _ if !document_extensions.is_empty() => &["href"],
            _ => continue,
        };
        for attribute in attributes {
            let Some(value) = element.attr(attribute) else {
                continue;
            };
            let candidates: Vec<&str> = if attribute.ends_with("srcset") {
                srcset_urls(value)
            } else {
                vec![value.trim()]
            };
            for candidate in candidates {
                if candidate.is_empty() || candidate.to_ascii_lowercase().starts_with("data:") {
                    continue;
                }
                let Ok(mut url) = base.join(candidate) else {
                    continue;
                };
                if !matches!(url.scheme(), "http" | "https")
                    || !url.has_host()
                    || !url.username().is_empty()
                    || url.password().is_some()
                {
                    continue;
                }
                if kind == MediaKind::Document {
                    let extension = url
                        .path()
                        .rsplit('/')
                        .next()
                        .and_then(|name| name.rsplit_once('.'))
                        .map(|(_, ext)| ext);
                    if !extension.is_some_and(|ext| {
                        document_extensions
                            .iter()
                            .any(|allowed| allowed.eq_ignore_ascii_case(ext))
                    }) {
                        continue;
                    }
                }
                url.set_fragment(None);
                if seen.insert(url.clone()) {
                    found.push(MediaDiscovery {
                        url,
                        source_page: source_page.clone(),
                        kind: if *attribute == "poster" {
                            MediaKind::Image
                        } else {
                            kind
                        },
                    });
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crawler::parser::parse_page;

    #[test]
    fn resolves_and_deduplicates_static_media() {
        let page = parse_page(
            r#"<base href="/assets/"><img src="a.jpg?q=1#x" data-src="a.jpg?q=1"
            srcset="b.jpg 1x, c.jpg 2x"><video src="v.mp4" poster="p.jpg">
            <source src="s.webm"></video><audio src="a.ogg"></audio>
            <img src="javascript:bad"><img src="http://[bad">"#,
            "https://example.org/page",
        )
        .unwrap();
        assert_eq!(
            page.media
                .iter()
                .map(|m| m.url.as_str())
                .collect::<Vec<_>>(),
            [
                "https://example.org/assets/a.jpg?q=1",
                "https://example.org/assets/b.jpg",
                "https://example.org/assets/c.jpg",
                "https://example.org/assets/v.mp4",
                "https://example.org/assets/p.jpg",
                "https://example.org/assets/s.webm",
                "https://example.org/assets/a.ogg",
            ]
        );
        assert!(
            page.media
                .iter()
                .all(|m| m.source_page == page.document_url)
        );
        assert_eq!(page.media[4].kind, MediaKind::Image);
    }

    #[test]
    fn ignores_data_payloads_in_srcset() {
        assert_eq!(
            srcset_urls("data:image/png;base64,AAAA 1x, real.png 2x"),
            ["real.png"]
        );
        assert_eq!(
            srcset_urls("a.png,b.png 2x, c.png 3x"),
            ["a.png", "b.png", "c.png"]
        );
    }

    #[test]
    fn documents_require_configured_extensions() {
        let url = Url::parse("https://example.org/").unwrap();
        let doc = Html::parse_document("<a href='report.PDF?x=2'>R</a><a href='other.zip'>Z</a>");
        let found = discover_media(&doc, &url, &url, &["pdf".into()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, MediaKind::Document);
        assert_eq!(found[0].url.query(), Some("x=2"));
    }
}
