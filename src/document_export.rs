//! Readable, offline HTML chapter extraction and TXT/EPUB export.

use scraper::{ElementRef, Html, Selector};
use std::io::{self, Write};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

/// A sanitized chapter. HTML attributes and external resources are omitted.
pub struct Chapter {
    pub title: String,
    pub language: String,
    pub text: String,
    pub xhtml: String,
    pub container: String,
    pub automatic: bool,
}

fn excluded(element: ElementRef<'_>) -> bool {
    let name = element.value().name();
    if matches!(
        name,
        "script"
            | "style"
            | "noscript"
            | "template"
            | "nav"
            | "header"
            | "footer"
            | "aside"
            | "form"
            | "button"
            | "iframe"
            | "svg"
            | "canvas"
            | "input"
    ) || element.attr("hidden").is_some()
        || element
            .attr("aria-hidden")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    let noise = [
        "comments",
        "comment",
        "chapter-comments",
        "sidebar",
        "navigation",
        "advertisement",
        "advert",
        "ads",
        "cookie",
        "social",
        "related",
        "share",
        "menu",
    ];
    element
        .attr("id")
        .into_iter()
        .chain(element.attr("class"))
        .flat_map(str::split_whitespace)
        .any(|token| noise.iter().any(|n| token.eq_ignore_ascii_case(n)))
}

#[derive(Default, Clone, Copy)]
struct Metrics {
    chars: i64,
    linked: i64,
    paragraphs: i64,
    elements: i64,
}

// Measure each subtree once. Prefer substantial, low-link-density containers.
fn measure<'a>(
    element: ElementRef<'a>,
    linked: bool,
    depth: usize,
    best: &mut Option<(i64, ElementRef<'a>)>,
) -> Metrics {
    if excluded(element) || depth > 256 {
        return Metrics::default();
    }
    let name = element.value().name();
    let linked = linked || name == "a";
    let mut m = Metrics {
        elements: 1,
        paragraphs: i64::from(name == "p"),
        ..Metrics::default()
    };
    for child in element.children() {
        if let Some(text) = child.value().as_text() {
            let count = text
                .split_whitespace()
                .map(|s| s.chars().count() as i64 + 1)
                .sum::<i64>();
            m.chars += count;
            if linked {
                m.linked += count;
            }
        } else if let Some(child) = ElementRef::wrap(child) {
            let sub = measure(child, linked, depth + 1, best);
            m.chars += sub.chars;
            m.linked += sub.linked;
            m.paragraphs += sub.paragraphs;
            m.elements += sub.elements;
        }
    }
    if matches!(name, "article" | "main" | "section" | "div" | "body") && m.chars >= 80 {
        let semantic = if matches!(name, "article" | "main") {
            180
        } else {
            0
        };
        let labels: Vec<_> = element
            .attr("id")
            .into_iter()
            .chain(element.attr("class"))
            .flat_map(str::split_whitespace)
            .map(str::to_ascii_lowercase)
            .collect();
        let chapter_hint = labels.iter().any(|label| {
            matches!(
                label.as_str(),
                "chapter"
                    | "chapter-content"
                    | "chapter-text"
                    | "chapter-body"
                    | "reader-content"
                    | "read-content"
                    | "arrticle"
            )
        });
        let hint = labels.iter().any(|label| {
            ["article", "content", "reader"]
                .iter()
                .any(|hint| label.contains(hint))
        });
        let score = m.chars - 2 * m.linked + m.paragraphs.min(100) * 40 - m.elements * 2
            + semantic
            + if chapter_hint {
                2500
            } else if hint {
                120
            } else {
                0
            };
        if score > 0 && best.as_ref().is_none_or(|(old, _)| score > *old) {
            *best = Some((score, element));
        }
    }
    m
}

fn describe(element: ElementRef<'_>) -> String {
    match element.attr("id") {
        Some(id) => format!("{}#{id}", element.value().name()),
        None => element.value().name().to_owned(),
    }
}

fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

fn escape(value: &str) -> String {
    let mut out = String::new();
    for c in value.chars().filter(|c| xml_char(*c)) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn render(element: ElementRef<'_>, depth: usize, text: &mut String, xhtml: &mut String) {
    if excluded(element) || depth > 256 {
        return;
    }
    let name = element.value().name();
    let tag = match name {
        "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "ul" | "ol" | "li"
        | "pre" | "code" | "em" | "strong" | "b" | "i" | "sup" | "sub" | "br" | "hr" | "div" => {
            name
        }
        "article" | "main" | "section" => "div",
        _ => "span",
    };
    let block = matches!(
        tag,
        "p" | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "blockquote"
            | "ul"
            | "ol"
            | "li"
            | "pre"
            | "div"
    );
    if block {
        text.push_str("\n\n");
    }
    if matches!(tag, "br" | "hr") {
        text.push_str(if tag == "br" { "\n" } else { "\n\n" });
        xhtml.push_str(if tag == "br" { "<br />" } else { "<hr />" });
        return;
    }
    xhtml.push('<');
    xhtml.push_str(tag);
    xhtml.push('>');
    for child in element.children() {
        if let Some(value) = child.value().as_text() {
            let value: &str = value;
            xhtml.push_str(&escape(value));
            for c in value.chars().filter(|c| xml_char(*c)) {
                if c.is_whitespace() {
                    if !text.ends_with(char::is_whitespace) && !text.is_empty() {
                        text.push(' ');
                    }
                } else {
                    text.push(c);
                }
            }
        } else if let Some(child) = ElementRef::wrap(child) {
            render(child, depth + 1, text, xhtml);
        }
    }
    xhtml.push_str("</");
    xhtml.push_str(tag);
    xhtml.push('>');
    if block {
        text.push_str("\n\n");
    }
}

fn clean_lines(raw: &str) -> String {
    let mut lines = Vec::new();
    let mut blank = true;
    for line in raw.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            if !blank {
                lines.push(String::new());
                blank = true;
            }
        } else {
            lines.push(line);
            blank = false;
        }
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// Select exactly one element, or automatically choose a readable container.
pub fn extract(html: &str, selector: Option<&str>, title: Option<&str>) -> io::Result<Chapter> {
    let document = Html::parse_document(html);
    let element = if let Some(selector) = selector {
        let selector = Selector::parse(selector).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid selector: {e:?}"),
            )
        })?;
        let mut matches = document.select(&selector);
        let element = matches
            .next()
            .ok_or_else(|| io::Error::other("selector matched no elements"))?;
        if matches.next().is_some() {
            return Err(io::Error::other(
                "selector matched multiple elements; choose one container",
            ));
        }
        element
    } else {
        let body = Selector::parse("body").expect("valid selector");
        let body = document
            .select(&body)
            .next()
            .ok_or_else(|| io::Error::other("no HTML body"))?;
        let mut best = None;
        measure(body, false, 0, &mut best);
        best.map_or(body, |(_, element)| element)
    };
    let mut text = String::new();
    let mut xhtml = String::new();
    render(element, 0, &mut text, &mut xhtml);
    let text = clean_lines(&text);
    if text.is_empty() {
        return Err(io::Error::other("selected container has no readable text"));
    }
    let title = title
        .map(str::to_owned)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            let selector = Selector::parse("h1, title").expect("valid selector");
            document
                .select(&selector)
                .map(|e| e.text().collect::<String>())
                .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
                .find(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "Untitled chapter".into());
    let html_tag = Selector::parse("html").expect("valid selector");
    let language = document
        .select(&html_tag)
        .next()
        .and_then(|e| e.attr("lang"))
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 35
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        .unwrap_or("und")
        .to_owned();
    Ok(Chapter {
        title,
        language,
        text,
        xhtml,
        container: describe(element),
        automatic: selector.is_none(),
    })
}

impl Chapter {
    /// Create a self-contained EPUB 3 archive with a single chapter and navigation.
    pub fn epub(&self) -> io::Result<Vec<u8>> {
        let cursor = io::Cursor::new(Vec::new());
        let mut zip = ZipWriter::new(cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        let title = escape(&self.title);
        let language = escape(&self.language);
        let hash = ring::digest::digest(&ring::digest::SHA256, self.xhtml.as_bytes());
        let id: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let date = httpdate::fmt_http_date(std::time::SystemTime::now());
        let parts: Vec<_> = date.split_whitespace().collect();
        let month = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]
        .iter()
        .position(|m| *m == parts[2])
        .unwrap_or(0)
            + 1;
        let modified = format!("{}-{month:02}-{}T{}Z", parts[3], parts[1], parts[4]);
        let container = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/package.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;
        let package = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="book-id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="book-id">urn:sha256:{id}</dc:identifier><dc:title>{title}</dc:title><dc:language>{language}</dc:language><meta property="dcterms:modified">{modified}</meta></metadata>
<manifest><item id="chapter" href="chapter.xhtml" media-type="application/xhtml+xml"/><item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/></manifest>
<spine><itemref idref="chapter"/></spine></package>"#
        );
        let chapter = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" lang="{language}" xml:lang="{language}"><head><title>{title}</title></head><body>{}</body></html>"#,
            self.xhtml
        );
        let nav = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops" lang="{language}" xml:lang="{language}"><head><title>Contents</title></head><body><nav epub:type="toc"><h1>Contents</h1><ol><li><a href="chapter.xhtml">{title}</a></li></ol></nav></body></html>"#
        );
        for (name, content) in [
            ("mimetype", "application/epub+zip"),
            ("META-INF/container.xml", container),
            ("OEBPS/package.opf", &package),
            ("OEBPS/chapter.xhtml", &chapter),
            ("OEBPS/nav.xhtml", &nav),
        ] {
            zip.start_file(name, options).map_err(io::Error::other)?;
            zip.write_all(content.as_bytes())?;
        }
        Ok(zip.finish().map_err(io::Error::other)?.into_inner())
    }
}
