//! Seam 1: file serving with Range, If-Range and HEAD (issue #87), driven
//! in-process through a cookie-jar HTTP client and the control face.
//! Assertions are on status codes, headers and payload bytes, never on the
//! Host's internals.

mod harness;

use std::path::{Path, PathBuf};

use harness::TestHost;
use reqwest::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
    ETAG, IF_RANGE, LAST_MODIFIED, RANGE,
};
use reqwest::StatusCode;
use serde_json::Value;
use tempfile::TempDir;

/// Reads the JSON body of a response, failing with the text on a bad payload.
async fn body_json(response: reqwest::Response) -> Value {
    response
        .json()
        .await
        .expect("the response body is JSON (docs/host-api.md)")
}

/// Pairs a Web Client and returns the response.
async fn pair(host: &TestHost, client: &reqwest::Client) -> reqwest::Response {
    client
        .post(format!("{}/api/pair", host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host")
}

/// The `root_id` of the Shared Folder named `name`, read from `GET /api/roots`
/// the way a client would.
async fn root_id_for(host: &TestHost, client: &reqwest::Client, name: &str) -> String {
    let response = client
        .get(format!("{}/api/roots", host.url()))
        .send()
        .await
        .expect("GET /api/roots reaches the Host");
    let body = body_json(response).await;
    body["roots"]
        .as_array()
        .expect("the roots response carries an array")
        .iter()
        .find(|root| root["name"] == name)
        .unwrap_or_else(|| panic!("the Shared Folder {name:?} is listed"))["root_id"]
        .as_str()
        .expect("each root carries a root_id")
        .to_string()
}

/// Percent-encodes one path segment, leaving the unreserved characters alone.
fn encode_segment(segment: &str) -> String {
    let mut out = String::new();
    for &byte in segment.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Percent-encodes a `/`-separated path segment by segment.
fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// A started Host with a named Shared Folder `Shared`, paired and with Approval
/// off, plus the folder's path and `root_id`.
struct Fixture {
    host: TestHost,
    root: PathBuf,
    root_id: String,
    /// The Session cookie value, for a raw request that must bypass a URL
    /// parser's dot-segment normalization.
    session_cookie: String,
}

impl Fixture {
    async fn start() -> Self {
        let mut host = TestHost::new();
        let root = host.shared_folder().join("Shared");
        std::fs::create_dir_all(&root).expect("the Shared Folder should be created");
        host.add_shared_folder(&root)
            .expect("adding the Shared Folder should persist");
        host.start().await;
        host.set_approval_required(false);
        let paired = pair(&host, host.client()).await;
        let session_cookie = paired
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .expect("pairing sets the Session cookie")
            .to_string();
        let root_id = root_id_for(&host, host.client(), "Shared").await;
        Self {
            host,
            root,
            root_id,
            session_cookie,
        }
    }

    /// Sends a raw HTTP/1.1 request with `raw_path` untouched, so a `.` or
    /// `..` segment reaches the Host instead of being normalized away by the
    /// client's URL parser. Returns the response head and body.
    async fn raw_get(&self, raw_path: &str) -> (String, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let base = self.host.url();
        let addr = base.trim_start_matches("http://");
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("the Host is listening");
        let request = format!(
            "GET /api/files/{}/{} HTTP/1.1\r\nHost: {addr}\r\nCookie: {}\r\nConnection: close\r\n\r\n",
            self.root_id, raw_path, self.session_cookie
        );
        stream
            .write_all(request.as_bytes())
            .await
            .expect("the request is written");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .await
            .expect("the response is read");
        let (head, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
        (head.to_string(), body.to_string())
    }

    /// The URL of a file under the Shared Folder; `path` is raw (already
    /// percent-encoded) and empty for the root.
    fn file_url(&self, path: &str) -> String {
        if path.is_empty() {
            format!("{}/api/files/{}", self.host.url(), self.root_id)
        } else {
            format!("{}/api/files/{}/{}", self.host.url(), self.root_id, path)
        }
    }

    /// Fetches a file with the default client.
    async fn get(&self, path: &str) -> reqwest::Response {
        self.host
            .client()
            .get(self.file_url(path))
            .send()
            .await
            .expect("GET /api/files reaches the Host")
    }
}

/// Writes `contents` to `path`, creating parent folders.
fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("the file's parent folder should exist");
    }
    std::fs::write(path, contents).expect("the file should be written");
}

/// Creates a directory link at `link` pointing at `target`: a symlink on Unix,
/// a junction on Windows (the platform's real link fixture).
fn create_dir_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("the symlink should be created");
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .status()
            .expect("mklink /J should run");
        assert!(status.success(), "mklink /J should create the junction");
    }
}

/// The file's modified time in milliseconds since the Unix epoch, computed the
/// way the contract's ETag is defined.
fn modified_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .expect("the file's metadata should be readable")
        .modified()
        .expect("the file has a modified time")
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the modified time is after the Unix epoch")
        .as_millis() as u64
}

/// One response header as a `&str`, or `None`.
fn header(response: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<&str> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
}

#[tokio::test]
async fn files_without_a_session_are_401_session_required() {
    let mut host = TestHost::new();
    let root = host.shared_folder().join("Shared");
    std::fs::create_dir_all(&root).expect("the Shared Folder should be created");
    write_file(&root.join("note.txt"), "hi");
    host.add_shared_folder(&root)
        .expect("adding the Shared Folder should persist");
    host.start().await;

    // The Session check comes before any root lookup, so even an unknown id is
    // 401 while no cookie is held.
    let response = host
        .client()
        .get(format!("{}/api/files/root_unknown/note.txt", host.url()))
        .send()
        .await
        .expect("GET /api/files reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "GET /api/files needs a live Session"
    );
    assert_eq!(
        header(&response, CACHE_CONTROL),
        Some("no-store"),
        "the 401 carries Cache-Control: no-store like the other JSON routes"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "session_required",
        "a missing Session cookie is 401 session_required, got: {body}"
    );

    host.stop().await;
}

#[tokio::test]
async fn get_a_file_returns_200_with_validators_and_content_disposition() {
    let mut fixture = Fixture::start().await;
    let name = "héllo wörld.txt";
    let path = fixture.root.join(name);
    write_file(&path, "hello world");

    let response = fixture.get(&encode_path(name)).await;
    assert_eq!(response.status(), StatusCode::OK);

    assert_eq!(
        header(&response, ACCEPT_RANGES),
        Some("bytes"),
        "a file advertises byte ranges"
    );
    let etag = header(&response, ETAG).expect("a file carries an ETag");
    assert_eq!(
        etag,
        format!("\"11-{}\"", modified_ms(&path)),
        "the ETag is the size and modified time, quoted"
    );
    assert!(
        header(&response, LAST_MODIFIED).is_some_and(|value| value.ends_with("GMT")),
        "a file carries an HTTP-date Last-Modified"
    );
    assert_eq!(
        header(&response, CONTENT_LENGTH),
        Some("11"),
        "the full response carries the file's size"
    );
    assert!(
        header(&response, CONTENT_TYPE).is_some_and(|value| value.starts_with("text/plain")),
        "the Content-Type is best-effort from the extension, got: {:?}",
        header(&response, CONTENT_TYPE)
    );
    let disposition =
        header(&response, CONTENT_DISPOSITION).expect("a file carries Content-Disposition");
    assert!(
        disposition.contains("attachment;"),
        "the download is an attachment, got: {disposition}"
    );
    assert!(
        disposition.contains("filename=\"h_llo w_rld.txt\""),
        "the ASCII fallback is present, got: {disposition}"
    );
    assert!(
        disposition.contains("filename*=UTF-8''h%C3%A9llo%20w%C3%B6rld.txt"),
        "the filename* carries the real UTF-8 name, got: {disposition}"
    );

    let body = response.bytes().await.expect("the body is bytes");
    assert_eq!(&body[..], b"hello world", "the whole file is served");

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_an_unknown_extension_is_octet_stream() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("data.unknownext"), "bytes");

    let response = fixture.get("data.unknownext").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        header(&response, CONTENT_TYPE),
        Some("application/octet-stream"),
        "an unknown extension falls back to application/octet-stream"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_with_a_range_from_an_offset_returns_206() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("numbers.txt"), "0123456789");

    let response = fixture
        .host
        .client()
        .get(fixture.file_url("numbers.txt"))
        .header(RANGE, "bytes=4-")
        .send()
        .await
        .expect("GET with Range reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::PARTIAL_CONTENT,
        "an open-ended range is a partial response"
    );
    assert_eq!(
        header(&response, CONTENT_RANGE),
        Some("bytes 4-9/10"),
        "the partial response says which bytes and the total"
    );
    assert_eq!(
        header(&response, CONTENT_LENGTH),
        Some("6"),
        "the partial response carries the remaining length"
    );
    assert_eq!(
        &response.bytes().await.expect("the body is bytes")[..],
        b"456789",
        "the remaining bytes from the requested offset are served"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_with_a_range_span_returns_206() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("numbers.txt"), "0123456789");

    let response = fixture
        .host
        .client()
        .get(fixture.file_url("numbers.txt"))
        .header(RANGE, "bytes=2-5")
        .send()
        .await
        .expect("GET with Range reaches the Host");
    assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        header(&response, CONTENT_RANGE),
        Some("bytes 2-5/10"),
        "a bounded range answers exactly that span"
    );
    assert_eq!(header(&response, CONTENT_LENGTH), Some("4"));
    assert_eq!(
        &response.bytes().await.expect("the body is bytes")[..],
        b"2345",
        "only the requested span is served"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_range_at_or_beyond_eof_is_416() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("numbers.txt"), "0123456789");

    for range in ["bytes=10-", "bytes=100-200"] {
        let response = fixture
            .host
            .client()
            .get(fixture.file_url("numbers.txt"))
            .header(RANGE, range)
            .send()
            .await
            .expect("GET with Range reaches the Host");
        assert_eq!(
            response.status(),
            StatusCode::RANGE_NOT_SATISFIABLE,
            "range {range:?} starts at or beyond EOF, so it is 416"
        );
        assert_eq!(
            header(&response, CONTENT_RANGE),
            Some("bytes */10"),
            "the 416 reports the file's real length"
        );
        let body = body_json(response).await;
        assert_eq!(
            body["error"]["code"], "range_not_satisfiable",
            "range {range:?} is 416 range_not_satisfiable, got: {body}"
        );
    }

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_multi_range_request_returns_the_whole_file_with_200() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("numbers.txt"), "0123456789");

    let response = fixture
        .host
        .client()
        .get(fixture.file_url("numbers.txt"))
        .header(RANGE, "bytes=0-1,3-4")
        .send()
        .await
        .expect("GET with Range reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a multi-range request is answered with the whole file"
    );
    assert_eq!(
        header(&response, CONTENT_RANGE),
        None,
        "the whole-file answer carries no Content-Range"
    );
    assert_eq!(
        &response.bytes().await.expect("the body is bytes")[..],
        b"0123456789",
        "the whole file is served"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn if_range_with_the_current_etag_resumes_from_the_offset() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("numbers.txt"), "0123456789");

    let first = fixture.get("numbers.txt").await;
    let etag = header(&first, ETAG)
        .expect("the first response carries an ETag")
        .to_string();

    let response = fixture
        .host
        .client()
        .get(fixture.file_url("numbers.txt"))
        .header(RANGE, "bytes=3-")
        .header(IF_RANGE, &etag)
        .send()
        .await
        .expect("GET with Range and If-Range reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::PARTIAL_CONTENT,
        "If-Range with the current ETag resumes from the offset"
    );
    assert_eq!(header(&response, CONTENT_RANGE), Some("bytes 3-9/10"));
    assert_eq!(
        &response.bytes().await.expect("the body is bytes")[..],
        b"3456789",
        "the bytes from the requested offset are served"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn if_range_with_a_stale_etag_returns_200_from_the_start() {
    let mut fixture = Fixture::start().await;
    let path = fixture.root.join("numbers.txt");
    write_file(&path, "0123456789");

    let first = fixture.get("numbers.txt").await;
    let stale_etag = header(&first, ETAG)
        .expect("the first response carries an ETag")
        .to_string();

    // The source changed size, so its ETag changed: the resume must not mix
    // the old and new versions.
    write_file(&path, "0123456789abc");

    let response = fixture
        .host
        .client()
        .get(fixture.file_url("numbers.txt"))
        .header(RANGE, "bytes=3-")
        .header(IF_RANGE, &stale_etag)
        .send()
        .await
        .expect("GET with Range and If-Range reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a stale If-Range falls back to the whole file"
    );
    assert_eq!(
        header(&response, CONTENT_RANGE),
        None,
        "the whole-file answer carries no Content-Range"
    );
    assert_eq!(
        &response.bytes().await.expect("the body is bytes")[..],
        b"0123456789abc",
        "the whole new version is served, never a mixed one"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn if_range_with_a_new_modified_time_and_the_same_size_returns_200() {
    let mut fixture = Fixture::start().await;
    let path = fixture.root.join("numbers.txt");
    write_file(&path, "0123456789");

    let first = fixture.get("numbers.txt").await;
    let stale_etag = header(&first, ETAG)
        .expect("the first response carries an ETag")
        .to_string();

    // Same bytes and size, but an older modified time: the ETag changes, so a
    // resume must restart rather than trust the stale validator.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("the file opens for writing");
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
        .expect("the modified time is set");
    drop(file);

    let response = fixture
        .host
        .client()
        .get(fixture.file_url("numbers.txt"))
        .header(RANGE, "bytes=3-")
        .header(IF_RANGE, &stale_etag)
        .send()
        .await
        .expect("GET with Range and If-Range reaches the Host");
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a changed modified time with the same size also falls back to 200"
    );
    assert_eq!(
        &response.bytes().await.expect("the body is bytes")[..],
        b"0123456789",
        "the whole file is served from the start"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn head_returns_the_same_headers_without_a_body() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("note.txt"), "hello");

    let get = fixture.get("note.txt").await;
    let head = fixture
        .host
        .client()
        .head(fixture.file_url("note.txt"))
        .send()
        .await
        .expect("HEAD /api/files reaches the Host");
    assert_eq!(head.status(), StatusCode::OK, "HEAD answers 200");
    for name in [
        ACCEPT_RANGES,
        ETAG,
        CONTENT_DISPOSITION,
        CONTENT_TYPE,
        CONTENT_LENGTH,
        LAST_MODIFIED,
    ] {
        let expected = header(&get, name.clone());
        let actual = header(&head, name.clone());
        assert_eq!(
            actual,
            expected,
            "HEAD carries the same {} as GET",
            name.as_str()
        );
    }
    let body = head.bytes().await.expect("the HEAD body is readable");
    assert!(body.is_empty(), "HEAD carries no body");

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_an_empty_file_returns_200_with_no_body_and_a_range_is_416() {
    let mut fixture = Fixture::start().await;
    write_file(&fixture.root.join("empty.txt"), "");

    let response = fixture.get("empty.txt").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(header(&response, CONTENT_LENGTH), Some("0"));
    assert!(
        response
            .bytes()
            .await
            .expect("the body is bytes")
            .is_empty(),
        "an empty file has no bytes"
    );

    let ranged = fixture
        .host
        .client()
        .get(fixture.file_url("empty.txt"))
        .header(RANGE, "bytes=0-")
        .send()
        .await
        .expect("GET with Range reaches the Host");
    assert_eq!(
        ranged.status(),
        StatusCode::RANGE_NOT_SATISFIABLE,
        "every range on an empty file starts at or beyond EOF"
    );
    assert_eq!(header(&ranged, CONTENT_RANGE), Some("bytes */0"));

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_a_folder_path_is_404_not_found() {
    let mut fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.root.join("Photos")).expect("the folder should be created");

    let response = fixture.get("Photos").await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "a path that names a folder is not a file"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "not_found",
        "a folder path is 404 not_found, got: {body}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_a_missing_file_is_404_not_found() {
    let mut fixture = Fixture::start().await;

    let response = fixture.get("Nope.txt").await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "not_found",
        "a missing file is 404 not_found, got: {body}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_an_unknown_root_is_404_not_found() {
    let mut fixture = Fixture::start().await;

    let response = fixture
        .host
        .client()
        .get(format!(
            "{}/api/files/root_00000000000000000000000000000000/note.txt",
            fixture.host.url()
        ))
        .send()
        .await
        .expect("GET /api/files reaches the Host");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "not_found",
        "an unknown root_id is 404 not_found, got: {body}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_a_path_through_an_escaping_link_is_403_outside_root() {
    let mut fixture = Fixture::start().await;
    let outside = TempDir::new().expect("the outside folder should exist");
    write_file(&outside.path().join("secret.txt"), "secret");
    create_dir_link(&fixture.root.join("escape"), outside.path());

    let response = fixture.get("escape/secret.txt").await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a link that resolves outside the Shared Folder is 403 outside_root"
    );
    let body = body_json(response).await;
    assert_eq!(
        body["error"]["code"], "outside_root",
        "a link escape is 403 outside_root, got: {body}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn get_refuses_invalid_paths_with_400_invalid_path() {
    let mut fixture = Fixture::start().await;
    std::fs::create_dir_all(fixture.root.join("a/b")).expect("the folder should be created");

    // An empty segment, a `.` or `..` segment, a backslash, a control
    // character, and a trailing empty segment are all refused before any disk
    // lookup. A raw request is used so a client's URL parser cannot normalize
    // the dot segments away before they reach the Host.
    for raw in ["a//b", "a/%2E/b", "%2E%2E/secret", "a%5Cb", "a%00b", "a/"] {
        let (head, body) = fixture.raw_get(raw).await;
        let status_line = head.lines().next().unwrap_or("");
        assert!(
            status_line.contains(" 400 "),
            "path {raw:?} is 400 invalid_path, got: {status_line}"
        );
        assert!(
            head.to_lowercase().contains("cache-control: no-store"),
            "the 400 for {raw:?} carries Cache-Control: no-store, got: {head}"
        );
        assert!(
            body.contains("\"code\":\"invalid_path\""),
            "path {raw:?} is 400 invalid_path, got: {body}"
        );
    }

    fixture.host.stop().await;
}
