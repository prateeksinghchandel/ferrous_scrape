//! Parse HTML without performing network requests or enforcing crawl scope.

use super::media::{MediaDiscovery, discover_media};
use scraper::{Html, Selector};
use std::{error::Error, fmt, sync::LazyLock};
use url::Url;

static TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("title").unwrap());
static BASE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("base[href]").unwrap());
static LINKS: LazyLock<Selector> = LazyLock::new(|| Selector::parse("a[href]").unwrap());

/// Information discovered in a single HTML document.
#[derive(Debug, PartialEq, Eq)]
pub struct ParsedPage {
    pub document_url: Url,
    /// The resolved HTML base URL, or the document URL when no usable base exists.
    pub base_url: Url,
    pub title: Option<String>,
    /// Resolved links in document order. Duplicates and fragments are preserved.
    pub links: Vec<Url>,
    pub warnings: Vec<ParseWarning>,
    /// Static media references, without fetching any assets.
    pub media: Vec<MediaDiscovery>,
}

/// Nonfatal problems encountered while resolving links.
#[derive(Debug, PartialEq, Eq)]
pub enum ParseWarning {
    InvalidBase {
        href: String,
    },
    EmptyLink,
    InvalidLink {
        href: String,
        error: url::ParseError,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    InvalidDocumentUrl(url::ParseError),
    UnsupportedDocumentUrl,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDocumentUrl(error) => write!(f, "invalid document URL: {error}"),
            Self::UnsupportedDocumentUrl => write!(f, "document URL must use HTTP or HTTPS"),
        }
    }
}

impl Error for ParseError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::InvalidDocumentUrl(error) => Some(error),
            Self::UnsupportedDocumentUrl => None,
        }
    }
}

fn is_web_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.has_host()
}

/// Parse HTML using the final response URL as the fallback base.
///
/// The first `base[href]` is resolved against the document URL. An invalid or
/// non-HTTP base falls back to the document URL and produces a warning.
/// Link discovery preserves valid non-HTTP URLs for the crawl policy to reject.
pub fn parse_page(html: &str, final_url: &str) -> Result<ParsedPage, ParseError> {
    parse_document(&Html::parse_document(html), final_url)
}

/// Discover links in an already parsed document.
pub fn parse_document(document: &Html, final_url: &str) -> Result<ParsedPage, ParseError> {
    let document_url = Url::parse(final_url).map_err(ParseError::InvalidDocumentUrl)?;
    if !is_web_url(&document_url) {
        return Err(ParseError::UnsupportedDocumentUrl);
    }

    let mut warnings = Vec::new();

    let title = document.select(&TITLE).next().and_then(|element| {
        let text = element.text().collect::<String>();
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        (!normalized.is_empty()).then_some(normalized)
    });

    let mut base_url = document_url.clone();
    if let Some(href) = document
        .select(&BASE)
        .next()
        .and_then(|element| element.attr("href"))
    {
        match document_url.join(href.trim()) {
            Ok(url) if is_web_url(&url) => base_url = url,
            _ => warnings.push(ParseWarning::InvalidBase {
                href: href.to_owned(),
            }),
        }
    }

    let mut links = Vec::new();
    for element in document.select(&LINKS) {
        let Some(href) = element.attr("href") else {
            continue;
        };
        let href = href.trim();
        if href.is_empty() {
            warnings.push(ParseWarning::EmptyLink);
            continue;
        }
        match base_url.join(href) {
            Ok(url) => links.push(url),
            Err(error) => warnings.push(ParseWarning::InvalidLink {
                href: href.to_owned(),
                error,
            }),
        }
    }

    let media = discover_media(document, &base_url, &document_url, &[]);
    Ok(ParsedPage {
        document_url,
        base_url,
        title,
        links,
        warnings,
        media,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_links_against_final_document_url() {
        let page = parse_page(
            r##"<title>  Example   page </title>
               <a href="../next?q=one&amp;x=two#part">Next</a>
               <a href="https://other.example/path">Other</a>
               <a href="#section">Section</a>"##,
            "https://example.com/docs/page",
        )
        .unwrap();
        assert_eq!(page.title.as_deref(), Some("Example page"));
        assert_eq!(
            page.links.iter().map(Url::as_str).collect::<Vec<_>>(),
            vec![
                "https://example.com/next?q=one&x=two#part",
                "https://other.example/path",
                "https://example.com/docs/page#section",
            ]
        );
        assert!(page.warnings.is_empty());
    }

    #[test]
    fn first_base_href_controls_resolution() {
        let page = parse_page(
            r##"<base href="/assets/"><base href="/ignored/"><a href="item">Item</a>"##,
            "https://example.com/docs/page",
        )
        .unwrap();
        assert_eq!(page.base_url.as_str(), "https://example.com/assets/");
        assert_eq!(page.links[0].as_str(), "https://example.com/assets/item");
        assert_eq!(page.title, None);
    }

    #[test]
    fn invalid_base_and_links_are_reported_without_losing_good_links() {
        let page = parse_page(
            r##"<base href="javascript:bad"><a href="http://[broken">Bad</a>
               <a href="  ">Empty</a><a href="/good">Good</a><a href="mailto:a@example.com">Mail</a>"##,
            "https://example.com/start",
        ).unwrap();
        assert_eq!(page.base_url.as_str(), "https://example.com/start");
        assert_eq!(
            page.links.iter().map(Url::as_str).collect::<Vec<_>>(),
            vec!["https://example.com/good", "mailto:a@example.com",]
        );
        assert!(matches!(
            page.warnings.as_slice(),
            [
                ParseWarning::InvalidBase { .. },
                ParseWarning::InvalidLink { .. },
                ParseWarning::EmptyLink,
            ]
        ));
    }

    #[test]
    fn rejects_invalid_document_urls() {
        assert!(matches!(
            parse_page("", "not a URL"),
            Err(ParseError::InvalidDocumentUrl(_))
        ));
        assert_eq!(
            parse_page("", "file:///tmp/page.html"),
            Err(ParseError::UnsupportedDocumentUrl)
        );
    }

    #[test]
    fn preserves_duplicate_links_and_relative_base() {
        let page = parse_page(
            r##"<title> </title><base href="../items/"><a href="a">A</a><a href="a">A</a>"##,
            "https://example.com/docs/page",
        )
        .unwrap();
        assert_eq!(page.title, None);
        assert_eq!(page.links[0].as_str(), "https://example.com/items/a");
        assert_eq!(page.links[0], page.links[1]);
    }
}
