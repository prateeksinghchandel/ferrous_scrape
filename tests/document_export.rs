use ferrous_scrape::document_export::extract;
use std::{
    fs,
    io::{Cursor, Read},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use zip::{CompressionMethod, ZipArchive};

const HTML: &str = r#"<!doctype html><html lang="fr"><head><title>Example &amp; title</title></head>
<body><nav>Navigation menu</nav><main><article id="chapter">
<h1>Chapter One</h1><p>The first paragraph has enough readable words to identify
the main content of this example document. <em>Emphasis</em> follows.</p>
<p>Second paragraph &amp; a line<br>break.</p><script>alert('bad')</script>
<aside>Advertising</aside><div class="comments">Comment text</div>
<p hidden>Hidden text</p></article></main><footer>Footer</footer></body></html>"#;

#[test]
fn extracts_one_container_and_preserves_structure() {
    let chapter = extract(HTML, Some("#chapter"), Some("Chapter & One")).unwrap();
    assert_eq!(chapter.title, "Chapter & One");
    assert_eq!(chapter.language, "fr");
    assert!(!chapter.automatic);
    assert!(chapter.text.contains("Chapter One\n\nThe first paragraph"));
    assert!(chapter.text.contains("a line\nbreak."));
    for noise in [
        "Navigation menu",
        "Advertising",
        "Comment text",
        "Hidden text",
        "alert(",
    ] {
        assert!(!chapter.text.contains(noise));
        assert!(!chapter.xhtml.contains(noise));
    }
    assert!(chapter.xhtml.contains("<em>Emphasis</em>"));
    assert!(chapter.xhtml.contains("&amp;"));
    assert!(extract(HTML, Some("p"), None).is_err());
    assert!(extract(HTML, Some("#missing"), None).is_err());
    assert!(extract(HTML, Some("[["), None).is_err());
}

#[test]
fn detects_readable_content_and_builds_epub() {
    let chapter = extract(HTML, None, Some("A & B")).unwrap();
    assert!(chapter.automatic);
    assert!(chapter.text.contains("Second paragraph"));
    assert!(!chapter.text.contains("Navigation menu"));
    let bytes = chapter.epub().unwrap();
    let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut mime = archive.by_index(0).unwrap();
    assert_eq!(mime.name().unwrap(), "mimetype");
    assert_eq!(mime.compression(), CompressionMethod::Stored);
    let mut value = String::new();
    mime.read_to_string(&mut value).unwrap();
    assert_eq!(value, "application/epub+zip");
    drop(mime);
    for (path, needle) in [
        ("META-INF/container.xml", "OEBPS/package.opf"),
        ("OEBPS/package.opf", "<dc:title>A &amp; B</dc:title>"),
        ("OEBPS/chapter.xhtml", "<em>Emphasis</em>"),
        ("OEBPS/nav.xhtml", "epub:type=\"toc\""),
    ] {
        let mut value = String::new();
        archive
            .by_name(path)
            .unwrap()
            .read_to_string(&mut value)
            .unwrap();
        assert!(value.contains(needle), "{path}");
    }
}

#[test]
fn prefers_chapter_container_over_page_wrappers() {
    let html = format!(
        "<div id='page-content'><article><div>Reading controls and page information</div><div id='arrticle'><p>{}</p></div></article></div>",
        "Readable chapter text. ".repeat(30)
    );
    let chapter = extract(&html, None, None).unwrap();
    assert_eq!(chapter.container, "div#arrticle");
    assert!(!chapter.text.contains("Reading controls"));
}

#[test]
fn cli_exports_and_protects_existing_files() {
    let dir = std::env::temp_dir().join(format!(
        "ferrous-document-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    let input = dir.join("page.html");
    let output = dir.join("page.txt");
    fs::write(&input, HTML).unwrap();
    let binary = env!("CARGO_BIN_EXE_ferrous_scrape");
    let run = |args: &[&str]| {
        Command::new(binary)
            .arg("extract")
            .arg("--input")
            .arg(&input)
            .args(args)
            .output()
            .unwrap()
    };
    assert!(
        run(&["--selector", "#chapter", "--format", "txt"])
            .status
            .success()
    );
    assert!(
        fs::read_to_string(&output)
            .unwrap()
            .contains("Second paragraph")
    );
    assert!(!run(&[]).status.success());
    assert!(run(&["--force"]).status.success());
    assert!(
        !run(&["--output", input.to_str().unwrap(), "--force"])
            .status
            .success()
    );
    let epub = run(&["--format", "epub", "--output", "-"]);
    assert!(epub.status.success());
    assert!(ZipArchive::new(Cursor::new(epub.stdout)).is_ok());
    assert!(!run(&["--format", "pdf"]).status.success());
    assert!(!run(&["--selector", "#missing"]).status.success());
    assert_eq!(fs::read_to_string(input).unwrap(), HTML);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_reads_html_from_stdin_and_writes_to_stdout() {
    use std::{io::Write, process::Stdio};
    let binary = env!("CARGO_BIN_EXE_ferrous_scrape");
    for format in ["txt", "epub"] {
        let mut child = Command::new(binary)
            .args([
                "extract",
                "--input",
                "-",
                "--selector",
                "#chapter",
                "--format",
                format,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(HTML.as_bytes())
            .unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("Selected container"));
        if format == "txt" {
            assert!(
                String::from_utf8(result.stdout)
                    .unwrap()
                    .contains("Second paragraph")
            );
        } else {
            assert!(ZipArchive::new(Cursor::new(result.stdout)).is_ok());
        }
    }
    let help = Command::new(binary)
        .args(["extract", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("--input -"));
    assert!(help.contains("Examples"));
}
