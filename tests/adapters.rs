use ferrous_scrape::web;
use serde_json::json;
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[tokio::test]
async fn web_requires_auth_and_rejects_private_destinations() {
    assert!(web::router("short").is_err());
    let token = "a".repeat(32);
    let router = web::router(&token).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = reqwest::Client::new();
    let url = format!("http://{address}/retrieve");
    let body = json!({"url": "http://127.0.0.1/"}).to_string();
    let request = || {
        client
            .post(&url)
            .header("content-type", "application/json")
            .body(body.clone())
    };
    assert_eq!(request().send().await.unwrap().status(), 401);
    let response = request().bearer_auth(token).send().await.unwrap();
    assert_eq!(response.status(), 400);
    assert!(response.text().await.unwrap().contains("Destination"));
    for _ in 0..59 {
        assert_eq!(
            request()
                .bearer_auth("a".repeat(32))
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    assert_eq!(
        request()
            .bearer_auth("a".repeat(32))
            .send()
            .await
            .unwrap()
            .status(),
        429
    );
    server.abort();
}

#[test]
fn tool_protocol_returns_structured_errors_and_schema() {
    let binary = env!("CARGO_BIN_EXE_ferrous_scrape");
    let schema = Command::new(binary).arg("tool-schema").output().unwrap();
    assert!(schema.status.success());
    let schema: serde_json::Value = serde_json::from_slice(&schema.stdout).unwrap();
    assert_eq!(schema["name"], "retrieve");
    let mut child = Command::new(binary)
        .arg("tool")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(
        input,
        r#"{{"id":"call-1","request":{{"url":"http://127.0.0.1/"}}}}"#
    )
    .unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["id"], "call-1");
    assert!(response["error"].is_string());
}

#[test]
fn oversized_tool_lines_do_not_drop_following_requests() {
    use ferrous_scrape::retrieval::MAX_REQUEST_BYTES;
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrous_scrape"))
        .arg("tool")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    // Exercise both a fully consumed oversized line and a longer partial read.
    writeln!(input, "{}", "x".repeat(MAX_REQUEST_BYTES)).unwrap();
    writeln!(input, "{}", "x".repeat(MAX_REQUEST_BYTES + 5000)).unwrap();
    writeln!(
        input,
        r#"{{"id":"next","request":{{"url":"http://127.0.0.1/"}}}}"#
    )
    .unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let responses: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(responses.len(), 3);
    assert_eq!(responses[0]["error"], "request too large");
    assert_eq!(responses[1]["error"], "request too large");
    assert_eq!(responses[2]["id"], "next");
    assert!(responses[2]["error"].is_string());
}

#[tokio::test]
async fn web_redirect_origins_are_server_limited() {
    let token = "b".repeat(32);
    assert!(web::router_with_redirect_origins(&token, &["http://127.0.0.1".into()]).is_err());
    let router =
        web::router_with_redirect_origins(&token, &["https://example.org".into()]).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    for (origin, expected) in [
        (
            "https://other.example",
            "redirect origin is not server-approved",
        ),
        (
            "http://127.0.0.1/",
            "redirect origin is not server-approved",
        ),
        (
            "https://example.org/path",
            "redirect origin is not server-approved",
        ),
        ("https://EXAMPLE.org/", "Destination"),
    ] {
        let response = client
            .post(format!("http://{address}/retrieve"))
            .bearer_auth(&token)
            .header("content-type", "application/json")
            .body(json!({"url":"http://127.0.0.1/", "redirect_origins":[origin]}).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        assert!(response.text().await.unwrap().contains(expected));
    }
    server.abort();
}

#[tokio::test]
async fn authentication_precedes_body_parsing_and_limits() {
    let token = "c".repeat(32);
    let router = web::router(&token).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let url = format!("http://{address}/retrieve");
    for (body, expected) in [
        ("{invalid".to_owned(), 400),
        ("{}".to_owned(), 422),
        (r#"{"url":42}"#.to_owned(), 422),
        ("x".repeat(20_000), 413),
    ] {
        let request = || {
            client
                .post(&url)
                .header("content-type", "application/json")
                .body(body.clone())
        };
        assert_eq!(request().send().await.unwrap().status(), 401);
        let status = request().bearer_auth(&token).send().await.unwrap().status();
        assert_eq!(status, expected);
    }
    server.abort();
}
