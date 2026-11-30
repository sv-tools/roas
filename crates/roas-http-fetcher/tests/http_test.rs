use roas::loader::{AsyncResourceFetcher, LoaderError, ResourceFetcher};
use roas_http_fetcher::{AsyncHttpFetcher, HttpFetchError, HttpFetcher};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{Sender, channel};
use std::thread::{self, JoinHandle};
use url::Url;

struct TestServer {
    base: Url,
    shutdown: Sender<()>,
    join: Option<JoinHandle<()>>,
}

struct TestResponse {
    status: u16,
    reason: &'static str,
    content_type: Option<&'static str>,
    location: Option<&'static str>,
    omit_content_length: bool,
    declared_content_length: Option<usize>,
    body: Vec<u8>,
}

impl TestResponse {
    fn ok_body(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            reason: "OK",
            content_type: None,
            location: None,
            omit_content_length: false,
            declared_content_length: None,
            body,
        }
    }

    fn without_content_length(mut self) -> Self {
        self.omit_content_length = true;
        self
    }

    fn with_declared_content_length(mut self, len: usize) -> Self {
        self.declared_content_length = Some(len);
        self
    }

    #[cfg(feature = "yaml")]
    fn with_content_type(mut self, ct: &'static str) -> Self {
        self.content_type = Some(ct);
        self
    }
}

impl TestServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&str) -> TestResponse + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        listener
            .set_nonblocking(true)
            .expect("set listener non-blocking");
        let base = Url::parse(&format!("http://{addr}/")).expect("parse base url");
        let (shutdown_tx, shutdown_rx) = channel::<()>();

        let join = thread::spawn(move || {
            loop {
                if shutdown_rx.try_recv().is_ok() {
                    return;
                }
                match listener.accept() {
                    Ok((stream, _)) => {
                        // Accepted sockets inherit non-blocking mode on some platforms.
                        stream.set_nonblocking(false).expect("blocking request");
                        stream
                            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                            .expect("request timeout");
                        let request_line = read_request_line(&stream);
                        let resp = handler(&request_line);
                        write_response(stream, resp);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => panic!("accept failed: {e}"),
                }
            }
        });

        Self {
            base,
            shutdown: shutdown_tx,
            join: Some(join),
        }
    }

    fn url(&self, path: &str) -> Url {
        self.base.join(path).expect("join path")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn read_request_line(stream: &TcpStream) -> String {
    let mut reader = BufReader::new(stream);
    let mut request = String::new();
    assert_ne!(reader.read_line(&mut request).expect("read request"), 0);
    // Consume complete headers before closing the connection with a response.
    let mut header = String::new();
    loop {
        header.clear();
        assert_ne!(reader.read_line(&mut header).expect("read header"), 0);
        if header == "\r\n" {
            break;
        }
    }
    request.trim_end().to_owned()
}

fn write_response(mut stream: TcpStream, resp: TestResponse) {
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nConnection: close\r\n",
        status = resp.status,
        reason = resp.reason,
    );
    if !resp.omit_content_length {
        let len = resp.declared_content_length.unwrap_or(resp.body.len());
        header.push_str(&format!("Content-Length: {len}\r\n"));
    }
    if let Some(ct) = resp.content_type {
        header.push_str(&format!("Content-Type: {ct}\r\n"));
    }
    if let Some(location) = resp.location {
        header.push_str(&format!("Location: {location}\r\n"));
    }
    header.push_str("\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(&resp.body);
}

#[test]
fn http_fetcher_returns_parsed_json_on_success() {
    let server = TestServer::start(|_req| TestResponse::ok_body(br#"{"hello":"world"}"#.to_vec()));
    let mut fetcher = HttpFetcher::new();
    let value = fetcher.fetch(&server.url("doc.json")).expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "hello": "world" }));
}

fn redirect_response(request: &str) -> TestResponse {
    if request.starts_with("GET /start ") {
        TestResponse {
            status: 302,
            reason: "Found",
            content_type: None,
            location: Some("/nested/document.json"),
            omit_content_length: false,
            declared_content_length: None,
            body: Vec::new(),
        }
    } else {
        assert!(request.starts_with("GET /nested/document.json "));
        TestResponse::ok_body(br#"{"$self":"../identity.json","$ref":"./other.json"}"#.to_vec())
    }
}

#[test]
fn document_metadata_retains_final_redirect_uri_and_caller_redirect_policy() {
    let server = TestServer::start(redirect_response);
    let mut fetcher = HttpFetcher::new();
    let loaded = fetcher.fetch_document(&server.url("start")).unwrap();
    assert_eq!(loaded.retrieval_uri, server.url("nested/document.json"));
    assert_eq!(loaded.document["$self"], "../identity.json");
    assert_eq!(loaded.document["$ref"], "./other.json");
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let error = HttpFetcher::with_client(client)
        .fetch_document(&server.url("start"))
        .unwrap_err();
    assert!(matches!(error, LoaderError::Fetch { .. }));
}

#[tokio::test]
async fn async_document_metadata_retains_final_redirect_uri() {
    let server = TestServer::start(redirect_response);
    let loaded = AsyncHttpFetcher::new()
        .fetch_document(&server.url("start"))
        .await
        .unwrap();
    assert_eq!(loaded.retrieval_uri, server.url("nested/document.json"));
    assert_eq!(loaded.document["$ref"], "./other.json");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    assert!(matches!(
        AsyncHttpFetcher::with_client(client)
            .fetch_document(&server.url("start"))
            .await,
        Err(LoaderError::Fetch { .. })
    ));
}

#[cfg(feature = "yaml")]
#[test]
fn redirected_yaml_uses_the_final_extension_when_content_type_is_absent() {
    let server = TestServer::start(|request| {
        if request.starts_with("GET /start ") {
            TestResponse {
                location: Some("/document.yaml"),
                ..redirect_response(request)
            }
        } else {
            TestResponse::ok_body(b"name: final\n".to_vec())
        }
    });
    let loaded = HttpFetcher::new()
        .fetch_document(&server.url("start"))
        .unwrap();
    assert_eq!(loaded.document, serde_json::json!({"name": "final"}));
    assert_eq!(loaded.retrieval_uri, server.url("document.yaml"));
}

fn yaml_blob_server(content_type: Option<&'static str>) -> TestServer {
    TestServer::start(move |request| {
        if request.contains(" /source.yaml ") {
            TestResponse {
                status: 302,
                reason: "Found",
                content_type: None,
                location: Some("/blob"),
                omit_content_length: false,
                declared_content_length: None,
                body: Vec::new(),
            }
        } else {
            TestResponse {
                content_type,
                ..TestResponse::ok_body(b"openapi: 3.1.0\n".to_vec())
            }
        }
    })
}

#[test]
fn requested_yaml_hint_survives_redirects_for_both_sync_apis() {
    for content_type in [
        None,
        Some("application/octet-stream"),
        Some("application/json"),
    ] {
        let server = yaml_blob_server(content_type);
        let uri = server.url("source.yaml");
        let mut fetcher = HttpFetcher::new();
        let plain = fetcher.fetch(&uri);
        let metadata = fetcher.fetch_document(&uri);
        if cfg!(feature = "yaml") && content_type != Some("application/json") {
            assert_eq!(plain.unwrap(), serde_json::json!({"openapi": "3.1.0"}));
            let loaded = metadata.unwrap();
            assert_eq!(loaded.retrieval_uri, server.url("blob"));
            assert_eq!(loaded.document["openapi"], "3.1.0");
        } else {
            assert!(matches!(plain, Err(LoaderError::Parse { .. })));
            assert!(matches!(metadata, Err(LoaderError::Parse { .. })));
        }
    }
}

#[tokio::test]
async fn requested_yaml_hint_survives_redirects_for_both_async_apis() {
    for content_type in [
        None,
        Some("application/octet-stream"),
        Some("application/json"),
    ] {
        let server = yaml_blob_server(content_type);
        let uri = server.url("source.yaml");
        let mut fetcher = AsyncHttpFetcher::new();
        let plain = fetcher.fetch(&uri).await;
        let metadata = fetcher.fetch_document(&uri).await;
        if cfg!(feature = "yaml") && content_type != Some("application/json") {
            assert_eq!(plain.unwrap(), serde_json::json!({"openapi": "3.1.0"}));
            let loaded = metadata.unwrap();
            assert_eq!(loaded.retrieval_uri, server.url("blob"));
            assert_eq!(loaded.document["openapi"], "3.1.0");
        } else {
            assert!(matches!(plain, Err(LoaderError::Parse { .. })));
            assert!(matches!(metadata, Err(LoaderError::Parse { .. })));
        }
    }
}

#[test]
fn http_fetcher_surfaces_non_2xx_as_loader_error_fetch_with_status() {
    let server = TestServer::start(|_req| TestResponse {
        status: 404,
        reason: "Not Found",
        content_type: None,
        location: None,
        omit_content_length: false,
        declared_content_length: None,
        body: b"missing".to_vec(),
    });
    let mut fetcher = HttpFetcher::new();
    let err = fetcher
        .fetch(&server.url("nope.json"))
        .expect_err("non-2xx must error");
    match err {
        LoaderError::Fetch { uri, source } => {
            assert!(uri.ends_with("/nope.json"));
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(matches!(
                http,
                HttpFetchError::Status { status } if status.as_u16() == 404
            ));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[test]
fn http_fetcher_surfaces_invalid_json_body_as_parse_error() {
    let server = TestServer::start(|_req| TestResponse::ok_body(b"not json".to_vec()));
    let mut fetcher = HttpFetcher::new();
    let err = fetcher
        .fetch(&server.url("bad.json"))
        .expect_err("invalid JSON must error");
    assert!(matches!(err, LoaderError::Parse { .. }));
}

#[cfg(feature = "yaml")]
#[test]
fn http_fetcher_parses_yaml_when_content_type_signals_yaml() {
    let body = b"name: pet\ncount: 3\n".to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("application/yaml")
    });
    let mut fetcher = HttpFetcher::new();
    let value = fetcher.fetch(&server.url("doc")).expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "name": "pet", "count": 3 }));
}

#[cfg(feature = "yaml")]
#[test]
fn http_fetcher_parses_yaml_from_url_extension_when_content_type_missing() {
    let body = b"items:\n  - a\n  - b\n".to_vec();
    let server = TestServer::start(move |_req| TestResponse::ok_body(body.clone()));
    let mut fetcher = HttpFetcher::new();
    let value = fetcher.fetch(&server.url("doc.yaml")).expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "items": ["a", "b"] }));
}

#[cfg(feature = "yaml")]
#[test]
fn http_fetcher_yaml_parse_error_surfaces_as_loader_error_parse() {
    // ` - foo: bar\nfoo: baz` would still parse; instead, use an
    // unambiguously-broken document (tab-indented, which YAML 1.2 forbids).
    let body = b"key:\n\tvalue: oops\n".to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("application/yaml")
    });
    let mut fetcher = HttpFetcher::new();
    let err = fetcher
        .fetch(&server.url("bad.yaml"))
        .expect_err("malformed YAML must error");
    assert!(matches!(err, LoaderError::Parse { .. }));
}

#[cfg(feature = "yaml")]
#[test]
fn http_fetcher_still_parses_json_when_content_type_is_json_despite_yaml_extension() {
    let body = br#"{"explicit":"json"}"#.to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("application/json")
    });
    let mut fetcher = HttpFetcher::new();
    let value = fetcher
        .fetch(&server.url("misleading.yaml"))
        .expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "explicit": "json" }));
}

#[test]
fn http_fetcher_surfaces_connection_refused_as_loader_error_fetch_request() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let url = Url::parse(&format!("http://{addr}/missing.json")).expect("url");

    let mut fetcher = HttpFetcher::new();
    let err = fetcher.fetch(&url).expect_err("no server must error");
    match err {
        LoaderError::Fetch { source, .. } => {
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(matches!(http, HttpFetchError::Request { .. }));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[test]
fn http_fetcher_rejects_non_http_scheme_with_unsupported_fetcher_uri() {
    let mut fetcher = HttpFetcher::new();
    let err = fetcher
        .fetch(&Url::parse("file:///tmp/x.json").unwrap())
        .expect_err("file:// must be rejected");
    assert!(matches!(err, LoaderError::UnsupportedFetcherUri(_)));
}

#[tokio::test]
async fn async_http_fetcher_rejects_non_http_scheme_with_unsupported_fetcher_uri() {
    let mut fetcher = AsyncHttpFetcher::new();
    let err = fetcher
        .fetch(&Url::parse("file:///tmp/x.json").unwrap())
        .await
        .expect_err("file:// must be rejected");
    assert!(matches!(err, LoaderError::UnsupportedFetcherUri(_)));
}

#[tokio::test]
async fn async_http_fetcher_returns_parsed_json_on_success() {
    let server = TestServer::start(|_req| TestResponse::ok_body(br#"{"hello":"world"}"#.to_vec()));
    let mut fetcher = AsyncHttpFetcher::new();
    let value = fetcher
        .fetch(&server.url("doc.json"))
        .await
        .expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "hello": "world" }));
}

#[tokio::test]
async fn async_http_fetcher_surfaces_non_2xx_as_loader_error_fetch_with_status() {
    let server = TestServer::start(|_req| TestResponse {
        status: 404,
        reason: "Not Found",
        content_type: None,
        location: None,
        omit_content_length: false,
        declared_content_length: None,
        body: b"missing".to_vec(),
    });
    let mut fetcher = AsyncHttpFetcher::new();
    let err = fetcher
        .fetch(&server.url("nope.json"))
        .await
        .expect_err("non-2xx must error");
    match err {
        LoaderError::Fetch { uri, source } => {
            assert!(uri.ends_with("/nope.json"));
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(matches!(
                http,
                HttpFetchError::Status { status } if status.as_u16() == 404
            ));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[tokio::test]
async fn async_http_fetcher_surfaces_connection_refused_as_loader_error_fetch_request() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    let url = Url::parse(&format!("http://{addr}/missing.json")).expect("url");

    let mut fetcher = AsyncHttpFetcher::new();
    let err = fetcher.fetch(&url).await.expect_err("no server must error");
    match err {
        LoaderError::Fetch { source, .. } => {
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(matches!(http, HttpFetchError::Request { .. }));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[cfg(feature = "yaml")]
#[tokio::test]
async fn async_http_fetcher_parses_yaml_when_content_type_signals_yaml() {
    let body = b"name: pet\ncount: 3\n".to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("application/yaml")
    });
    let mut fetcher = AsyncHttpFetcher::new();
    let value = fetcher.fetch(&server.url("doc")).await.expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "name": "pet", "count": 3 }));
}

#[cfg(feature = "yaml")]
#[tokio::test]
async fn async_http_fetcher_parses_yaml_from_url_extension_when_content_type_missing() {
    let body = b"items:\n  - a\n  - b\n".to_vec();
    let server = TestServer::start(move |_req| TestResponse::ok_body(body.clone()));
    let mut fetcher = AsyncHttpFetcher::new();
    let value = fetcher
        .fetch(&server.url("doc.yaml"))
        .await
        .expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "items": ["a", "b"] }));
}

#[cfg(feature = "yaml")]
#[tokio::test]
async fn async_http_fetcher_yaml_parse_error_surfaces_as_loader_error_parse() {
    let body = b"key:\n\tvalue: oops\n".to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("application/yaml")
    });
    let mut fetcher = AsyncHttpFetcher::new();
    let err = fetcher
        .fetch(&server.url("bad.yaml"))
        .await
        .expect_err("malformed YAML must error");
    assert!(matches!(err, LoaderError::Parse { .. }));
}

#[cfg(feature = "yaml")]
#[tokio::test]
async fn async_http_fetcher_still_parses_json_when_content_type_is_json_despite_yaml_extension() {
    let body = br#"{"explicit":"json"}"#.to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("application/json")
    });
    let mut fetcher = AsyncHttpFetcher::new();
    let value = fetcher
        .fetch(&server.url("misleading.yaml"))
        .await
        .expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "explicit": "json" }));
}

fn text_response(request: &str) -> TestResponse {
    if request.starts_with("GET /start ") {
        redirect_response(request)
    } else if request.starts_with("GET /missing ") {
        TestResponse {
            status: 404,
            reason: "Not Found",
            content_type: None,
            location: None,
            omit_content_length: false,
            declared_content_length: None,
            body: Vec::new(),
        }
    } else if request.starts_with("GET /broken ") {
        TestResponse::ok_body(b"{".to_vec())
    } else {
        assert!(request.starts_with("GET /nested/document.json "));
        TestResponse::ok_body("{ \"title\": \"caf\u{e9}\" }\n".as_bytes().to_vec())
    }
}

fn refused() -> Url {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    Url::parse(&format!("http://{addr}/missing.json")).expect("url")
}

#[test]
fn http_fetcher_returns_the_body_a_document_was_parsed_from() {
    let server = TestServer::start(text_response);
    let mut fetcher = HttpFetcher::new();
    let (loaded, text) = fetcher.fetch_document_text(&server.url("start")).unwrap();
    assert_eq!(loaded.retrieval_uri, server.url("nested/document.json"));
    assert_eq!(loaded.document, serde_json::json!({ "title": "caf\u{e9}" }));
    assert_eq!(text, "{ \"title\": \"caf\u{e9}\" }\n");

    for (url, expected) in [
        (server.url("missing"), "fetch"),
        (server.url("broken"), "parse"),
        (refused(), "fetch"),
        (Url::parse("ftp://example.test/x.json").unwrap(), "scheme"),
    ] {
        let error = fetcher.fetch_document_text(&url).unwrap_err();
        let kind = match error {
            LoaderError::Fetch { .. } => "fetch",
            LoaderError::Parse { .. } => "parse",
            LoaderError::UnsupportedFetcherUri(_) => "scheme",
            other => panic!("{other:?}"),
        };
        assert_eq!(kind, expected, "{url}");
    }
}

#[tokio::test]
async fn async_http_fetcher_returns_the_body_a_document_was_parsed_from() {
    let server = TestServer::start(text_response);
    let mut fetcher = AsyncHttpFetcher::new();
    let (loaded, text) = fetcher
        .fetch_document_text(&server.url("start"))
        .await
        .unwrap();
    assert_eq!(loaded.retrieval_uri, server.url("nested/document.json"));
    assert_eq!(loaded.document, serde_json::json!({ "title": "caf\u{e9}" }));
    assert_eq!(text, "{ \"title\": \"caf\u{e9}\" }\n");

    for (url, expected) in [
        (server.url("missing"), "fetch"),
        (server.url("broken"), "parse"),
        (refused(), "fetch"),
        (Url::parse("ftp://example.test/x.json").unwrap(), "scheme"),
    ] {
        let error = fetcher.fetch_document_text(&url).await.unwrap_err();
        let kind = match error {
            LoaderError::Fetch { .. } => "fetch",
            LoaderError::Parse { .. } => "parse",
            LoaderError::UnsupportedFetcherUri(_) => "scheme",
            other => panic!("{other:?}"),
        };
        assert_eq!(kind, expected, "{url}");
    }
}

#[test]
fn http_fetcher_rejects_oversized_response_with_and_without_content_length() {
    let payload = br#"{"hello":"world-that-is-too-large"}"#.to_vec();
    let payload_len = payload.len();
    let payload_for_stream = payload.clone();
    let server = TestServer::start(move |req| {
        if req.starts_with("GET /stream ") {
            TestResponse::ok_body(payload_for_stream.clone()).without_content_length()
        } else {
            TestResponse::ok_body(payload.clone())
        }
    });

    let mut fetcher = HttpFetcher::new().with_max_body_bytes(16);
    for path in ["sized.json", "stream"] {
        let err = fetcher
            .fetch(&server.url(path))
            .expect_err("oversized body must fail");
        match err {
            LoaderError::Fetch { source, .. } => {
                let http = source
                    .downcast_ref::<HttpFetchError>()
                    .expect("HttpFetchError");
                assert!(matches!(http, HttpFetchError::BodyTooLarge { limit: 16 }));
            }
            other => panic!("expected LoaderError::Fetch, got {other:?}"),
        }
    }

    // Exact boundary (`body.len() == max_body_bytes`) must succeed.
    let mut exact = HttpFetcher::new().with_max_body_bytes(payload_len);
    assert_eq!(
        exact.fetch(&server.url("sized.json")).unwrap(),
        serde_json::json!({ "hello": "world-that-is-too-large" })
    );
    assert_eq!(
        exact.fetch(&server.url("stream")).unwrap(),
        serde_json::json!({ "hello": "world-that-is-too-large" })
    );
}

#[tokio::test]
async fn async_http_fetcher_rejects_oversized_response_with_and_without_content_length() {
    let payload = br#"{"hello":"world-that-is-too-large"}"#.to_vec();
    let payload_len = payload.len();
    let payload_for_stream = payload.clone();
    let server = TestServer::start(move |req| {
        if req.starts_with("GET /stream ") {
            TestResponse::ok_body(payload_for_stream.clone()).without_content_length()
        } else {
            TestResponse::ok_body(payload.clone())
        }
    });

    let mut fetcher = AsyncHttpFetcher::new().with_max_body_bytes(16);
    for path in ["sized.json", "stream"] {
        let err = fetcher
            .fetch(&server.url(path))
            .await
            .expect_err("oversized body must fail");
        match err {
            LoaderError::Fetch { source, .. } => {
                let http = source
                    .downcast_ref::<HttpFetchError>()
                    .expect("HttpFetchError");
                assert!(matches!(http, HttpFetchError::BodyTooLarge { limit: 16 }));
            }
            other => panic!("expected LoaderError::Fetch, got {other:?}"),
        }
    }

    // Exact boundary (`body.len() == max_body_bytes`) must succeed.
    let mut exact = AsyncHttpFetcher::new().with_max_body_bytes(payload_len);
    assert_eq!(
        exact.fetch(&server.url("sized.json")).await.unwrap(),
        serde_json::json!({ "hello": "world-that-is-too-large" })
    );
    assert_eq!(
        exact.fetch(&server.url("stream")).await.unwrap(),
        serde_json::json!({ "hello": "world-that-is-too-large" })
    );
}

#[test]
fn http_fetcher_rejects_non_http_redirect_and_excessive_redirect_loops() {
    let server = TestServer::start(|req| {
        if req.starts_with("GET /to-file ") {
            TestResponse {
                status: 302,
                reason: "Found",
                content_type: None,
                location: Some("file:///etc/passwd"),
                omit_content_length: false,
                declared_content_length: None,
                body: Vec::new(),
            }
        } else {
            TestResponse {
                status: 302,
                reason: "Found",
                content_type: None,
                location: Some("/loop"),
                omit_content_length: false,
                declared_content_length: None,
                body: Vec::new(),
            }
        }
    });
    let mut fetcher = HttpFetcher::new();
    assert!(matches!(
        fetcher.fetch(&server.url("to-file")),
        Err(LoaderError::Fetch { .. })
    ));
    assert!(matches!(
        fetcher.fetch(&server.url("loop")),
        Err(LoaderError::Fetch { .. })
    ));
}

#[cfg(feature = "yaml")]
#[test]
fn http_fetcher_parses_yaml_served_as_text_plain_with_yaml_extension() {
    let body = b"title: Petstore\n".to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("text/plain; charset=utf-8")
    });
    let mut fetcher = HttpFetcher::new();
    let value = fetcher.fetch(&server.url("spec.yaml")).expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "title": "Petstore" }));
}

#[cfg(feature = "yaml")]
#[tokio::test]
async fn async_http_fetcher_parses_yaml_served_as_text_plain_with_yaml_extension() {
    let body = b"title: Petstore\n".to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(body.clone()).with_content_type("text/plain; charset=utf-8")
    });
    let mut fetcher = AsyncHttpFetcher::new();
    let value = fetcher
        .fetch(&server.url("spec.yaml"))
        .await
        .expect("fetch ok");
    assert_eq!(value, serde_json::json!({ "title": "Petstore" }));
}

#[test]
fn http_fetcher_surfaces_truncated_body_as_body_io() {
    let server = TestServer::start(|_req| {
        TestResponse::ok_body(b"{\"partial\":".to_vec()).with_declared_content_length(100)
    });
    let url = server.url("truncated.json");
    let err = HttpFetcher::new()
        .fetch(&url)
        .expect_err("truncated body must fail");
    match err {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, url.as_str());
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(
                matches!(http, HttpFetchError::BodyIo { .. }),
                "expected BodyIo, got {http:?}"
            );
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[tokio::test]
async fn async_http_fetcher_surfaces_truncated_body_as_body_error() {
    let server = TestServer::start(|_req| {
        TestResponse::ok_body(b"{\"partial\":".to_vec()).with_declared_content_length(100)
    });
    let url = server.url("truncated.json");
    let err = AsyncHttpFetcher::new()
        .fetch(&url)
        .await
        .expect_err("truncated body must fail");
    match err {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, url.as_str());
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(
                matches!(http, HttpFetchError::Body { .. }),
                "expected Body, got {http:?}"
            );
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

struct DelayedServer {
    base: Url,
    release: Sender<()>,
    join: Option<JoinHandle<()>>,
}

impl DelayedServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let addr = listener.local_addr().expect("local addr");
        let base = Url::parse(&format!("http://{addr}/")).expect("parse base url");
        let (release_tx, release_rx) = channel::<()>();
        let join = thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                let _ = read_request_line(&stream);
                // Hold the socket open until the test drops the server (or 5s fallback).
                let _ = release_rx.recv_timeout(std::time::Duration::from_secs(5));
            }
        });
        Self {
            base,
            release: release_tx,
            join: Some(join),
        }
    }

    fn url(&self, path: &str) -> Url {
        self.base.join(path).expect("join path")
    }
}

impl Drop for DelayedServer {
    fn drop(&mut self) {
        let _ = self.release.send(());
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[test]
fn http_fetcher_surfaces_client_timeout_as_request_error() {
    let server = DelayedServer::start();
    let client = roas_http_fetcher::reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_millis(50))
        .build()
        .expect("build client");
    let url = server.url("slow.json");
    let err = HttpFetcher::with_client(client)
        .fetch(&url)
        .expect_err("timeout must error");
    match err {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, url.as_str());
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(
                matches!(http, HttpFetchError::Request { source } if source.is_timeout()),
                "expected timeout Request error, got {http:?}"
            );
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[tokio::test]
async fn async_http_fetcher_surfaces_client_timeout_as_request_error() {
    let server = DelayedServer::start();
    let client = roas_http_fetcher::reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(50))
        .build()
        .expect("build client");
    let url = server.url("slow.json");
    let err = AsyncHttpFetcher::with_client(client)
        .fetch(&url)
        .await
        .expect_err("timeout must error");
    match err {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, url.as_str());
            let http = source
                .downcast_ref::<HttpFetchError>()
                .expect("source must be HttpFetchError");
            assert!(
                matches!(http, HttpFetchError::Request { source } if source.is_timeout()),
                "expected timeout Request error, got {http:?}"
            );
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[cfg(feature = "yaml")]
#[test]
fn http_fetcher_fetch_document_text_parses_yaml() {
    let body = "title: caf\u{e9}\ncount: 2\n";
    let bytes = body.as_bytes().to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(bytes.clone()).with_content_type("application/yaml")
    });
    let url = server.url("doc.yaml");
    let (loaded, text) = HttpFetcher::new()
        .fetch_document_text(&url)
        .expect("fetch YAML document text ok");
    assert_eq!(loaded.retrieval_uri, url);
    assert_eq!(
        loaded.document,
        serde_json::json!({ "title": "caf\u{e9}", "count": 2 })
    );
    assert_eq!(text, body);
}

#[cfg(feature = "yaml")]
#[tokio::test]
async fn async_http_fetcher_fetch_document_text_parses_yaml() {
    let body = "title: caf\u{e9}\ncount: 2\n";
    let bytes = body.as_bytes().to_vec();
    let server = TestServer::start(move |_req| {
        TestResponse::ok_body(bytes.clone()).with_content_type("application/yaml")
    });
    let url = server.url("doc.yaml");
    let (loaded, text) = AsyncHttpFetcher::new()
        .fetch_document_text(&url)
        .await
        .expect("fetch YAML document text ok");
    assert_eq!(loaded.retrieval_uri, url);
    assert_eq!(
        loaded.document,
        serde_json::json!({ "title": "caf\u{e9}", "count": 2 })
    );
    assert_eq!(text, body);
}

#[cfg(feature = "yaml")]
#[tokio::test]
async fn async_redirected_yaml_uses_the_final_extension_when_content_type_is_absent() {
    let server = TestServer::start(|request| {
        if request.starts_with("GET /start ") {
            TestResponse {
                location: Some("/document.yaml"),
                ..redirect_response(request)
            }
        } else {
            TestResponse::ok_body(b"name: final\n".to_vec())
        }
    });
    let loaded = AsyncHttpFetcher::new()
        .fetch_document(&server.url("start"))
        .await
        .unwrap();
    assert_eq!(loaded.document, serde_json::json!({"name": "final"}));
    assert_eq!(loaded.retrieval_uri, server.url("document.yaml"));
}

fn redirect_to(location: &'static str) -> TestResponse {
    TestResponse {
        status: 302,
        reason: "Found",
        content_type: None,
        location: Some(location),
        omit_content_length: false,
        declared_content_length: None,
        body: Vec::new(),
    }
}

fn redirect_error_server() -> TestServer {
    TestServer::start(|request| {
        if request.starts_with("GET /to-404 ") {
            redirect_to("/missing.json")
        } else if request.starts_with("GET /missing.json ") {
            TestResponse {
                status: 404,
                reason: "Not Found",
                content_type: None,
                location: None,
                omit_content_length: false,
                declared_content_length: None,
                body: b"gone".to_vec(),
            }
        } else if request.starts_with("GET /to-big ") {
            redirect_to("/big.json")
        } else if request.starts_with("GET /big.json ") {
            TestResponse::ok_body(br#"{"payload":"oversized-response"}"#.to_vec())
        } else if request.starts_with("GET /to-truncated ") {
            redirect_to("/truncated.json")
        } else {
            TestResponse::ok_body(b"{\"partial\":".to_vec()).with_declared_content_length(100)
        }
    })
}

#[test]
fn http_fetcher_reports_final_redirect_uri_on_status_and_body_errors() {
    let server = redirect_error_server();
    let mut fetcher = HttpFetcher::new().with_max_body_bytes(16);

    match fetcher.fetch(&server.url("to-404")).unwrap_err() {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, server.url("missing.json").as_str());
            let http = source.downcast_ref::<HttpFetchError>().unwrap();
            assert!(matches!(
                http,
                HttpFetchError::Status { status } if status.as_u16() == 404
            ));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }

    match fetcher.fetch(&server.url("to-big")).unwrap_err() {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, server.url("big.json").as_str());
            let http = source.downcast_ref::<HttpFetchError>().unwrap();
            assert!(matches!(http, HttpFetchError::BodyTooLarge { limit: 16 }));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }

    let mut unbounded = HttpFetcher::new();
    match unbounded.fetch(&server.url("to-truncated")).unwrap_err() {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, server.url("truncated.json").as_str());
            let http = source.downcast_ref::<HttpFetchError>().unwrap();
            assert!(matches!(http, HttpFetchError::BodyIo { .. }));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}

#[tokio::test]
async fn async_http_fetcher_reports_final_redirect_uri_on_status_and_body_errors() {
    let server = redirect_error_server();
    let mut fetcher = AsyncHttpFetcher::new().with_max_body_bytes(16);

    match fetcher.fetch(&server.url("to-404")).await.unwrap_err() {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, server.url("missing.json").as_str());
            let http = source.downcast_ref::<HttpFetchError>().unwrap();
            assert!(matches!(
                http,
                HttpFetchError::Status { status } if status.as_u16() == 404
            ));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }

    match fetcher.fetch(&server.url("to-big")).await.unwrap_err() {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, server.url("big.json").as_str());
            let http = source.downcast_ref::<HttpFetchError>().unwrap();
            assert!(matches!(http, HttpFetchError::BodyTooLarge { limit: 16 }));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }

    let mut unbounded = AsyncHttpFetcher::new();
    match unbounded
        .fetch(&server.url("to-truncated"))
        .await
        .unwrap_err()
    {
        LoaderError::Fetch { uri, source } => {
            assert_eq!(uri, server.url("truncated.json").as_str());
            let http = source.downcast_ref::<HttpFetchError>().unwrap();
            assert!(matches!(http, HttpFetchError::Body { .. }));
        }
        other => panic!("expected LoaderError::Fetch, got {other:?}"),
    }
}
