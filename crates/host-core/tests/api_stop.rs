//! Seam 1: `Host::stop` aborts active Transfers and keeps resumable Partials
//! (issue #130, docs/host-api.md Â§6.1â€“Â§6.5, Â§8.2, Â§8.3).
//!
//! The tests drive a real Host in-process on an ephemeral port with temporary
//! Shared and Receive Folders: raw TCP downloads from `/api/files`, receives
//! through `POST /api/receive` plus partially written `PUT`s, and `GET
//! /api/events` feed streams parsed one SSE block at a time. Assertions are on
//! status codes, bodies, bytes on disk and feed payloads â€” never on the Host's
//! internals.
//!
//! Offers are still backlog (#23, #48â€“#50): `docs/host-api.md` Â§8.2's `offers`
//! array is always empty, so there is nothing for a Stop to end and this suite
//! adds no Offer store, route or persisted state.

mod harness;

use std::path::PathBuf;
use std::time::Duration;

use harness::TestHost;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;

/// The size of the downloaded file: large enough that the Host cannot finish
/// writing it into kernel socket buffers while the test reads only part of it,
/// so an in-flight download is observably `running` with partial `bytes`.
const DOWNLOAD_SIZE: usize = 8 * 1024 * 1024;
/// How many body bytes the test reads before pausing on the connection.
const PARTIAL_READ: usize = 16 * 1024;
/// How long a test waits for one SSE frame before failing.
const EVENT_TIMEOUT: Duration = Duration::from_secs(5);
/// The quiet window the test observes after a Stop to catch bytes or events
/// that arrive late.
const QUIET: Duration = Duration::from_millis(300);

// ---- raw HTTP/1.1 downloads (the shape the api_transfers suite uses) -------

/// A raw HTTP/1.1 response head, parsed, with the body left unread on the
/// stream so the test controls exactly how much it reads â€” and when it stops.
struct RawResponse {
    stream: tokio::net::TcpStream,
    status: u16,
    content_length: u64,
}

/// A started Host with a Shared Folder, a paired Web Client, the folder's
/// `root_id` and the Session cookie for raw requests.
struct Fixture {
    host: TestHost,
    root: PathBuf,
    root_id: String,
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

        let paired = host
            .client()
            .post(format!("{}/api/pair", host.url()))
            .json(&serde_json::json!({ "client": "web" }))
            .send()
            .await
            .expect("POST /api/pair reaches the Host");
        let session_cookie = paired
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .expect("pairing sets the Session cookie")
            .to_string();

        let root_id = {
            let roots = host
                .client()
                .get(format!("{}/api/roots", host.url()))
                .send()
                .await
                .expect("GET /api/roots reaches the Host");
            let body = roots.json::<Value>().await.expect("the roots body is JSON");
            body["roots"]
                .as_array()
                .expect("the roots response carries an array")
                .iter()
                .find(|root| root["name"] == "Shared")
                .unwrap_or_else(|| panic!("the Shared Folder Shared is listed"))["root_id"]
                .as_str()
                .expect("each root carries a root_id")
                .to_string()
        };

        Self {
            host,
            root,
            root_id,
            session_cookie,
        }
    }

    /// Writes `contents` to `name` under the Shared Folder.
    fn write(&self, name: &str, contents: &[u8]) {
        std::fs::write(self.root.join(name), contents).expect("the file should be written");
    }

    /// Sends a raw HTTP/1.1 `GET` carrying the Session cookie, reads the
    /// response head byte by byte (so no body byte is pulled past it), and
    /// returns it with the unread body stream.
    async fn raw_get(&self, name: &str) -> RawResponse {
        let addr = self.host.url().trim_start_matches("http://").to_string();
        let mut stream = tokio::net::TcpStream::connect(&addr)
            .await
            .expect("the Host is listening");
        let request = format!(
            "GET /api/files/{root_id}/{name} HTTP/1.1\r\n\
             Host: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n",
            root_id = self.root_id,
            name = name,
            addr = addr,
            cookie = self.session_cookie,
        );
        stream
            .write_all(request.as_bytes())
            .await
            .expect("the request is written");

        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            stream
                .read_exact(&mut byte)
                .await
                .expect("the response head arrives");
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).expect("the response head is ASCII");
        let status: u16 = head
            .lines()
            .next()
            .unwrap_or("")
            .split(' ')
            .nth(1)
            .unwrap_or("0")
            .parse()
            .expect("the status line carries a status code");
        let content_length = head
            .to_lowercase()
            .split("\r\n")
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);

        RawResponse {
            stream,
            status,
            content_length,
        }
    }

    /// The Transfers listed by `GET /api/transfers` for `client`.
    async fn listed_transfers(&self, client: &reqwest::Client) -> Vec<Value> {
        let body = client
            .get(format!("{}/api/transfers", self.host.url()))
            .send()
            .await
            .expect("GET /api/transfers reaches the Host")
            .json::<Value>()
            .await
            .expect("the transfers body is JSON");
        body["transfers"]
            .as_array()
            .expect("the listing carries a transfers array")
            .clone()
    }
}

// ---- the Progress Feed reader (the shape the api_events suite uses) --------

/// One parsed Server-Sent Events block: its `event`, `data`, `retry` or comment
/// line, whichever it carries.
#[derive(Debug, Default)]
struct SseFrame {
    event: Option<String>,
    data: Option<String>,
    retry: Option<String>,
    comment: Option<String>,
}

impl SseFrame {
    /// The parsed JSON `data` body, panicking when the frame has none.
    fn json(&self) -> Value {
        let data = self
            .data
            .as_deref()
            .unwrap_or_else(|| panic!("the frame carries data, got: {self:?}"));
        serde_json::from_str(data).unwrap_or_else(|error| panic!("data is JSON: {error}: {data}"))
    }
}

/// A live `GET /api/events` response, parsed one SSE block at a time.
struct SseReader {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl SseReader {
    /// Opens the Progress Feed with `client`'s cookie jar and returns the
    /// streaming response once its headers arrive.
    async fn open(client: &reqwest::Client, url: &str) -> Self {
        let response = client
            .get(format!("{url}/api/events"))
            .send()
            .await
            .expect("GET /api/events reaches the Host");
        Self {
            response,
            buffer: Vec::new(),
        }
    }

    /// The next non-empty SSE block, or `None` when the body ends.
    async fn next_frame(&mut self) -> Option<SseFrame> {
        loop {
            if let Some(position) = find_blank_line(&self.buffer) {
                let block: Vec<u8> = self.buffer.drain(..position + 2).collect();
                let text = String::from_utf8_lossy(&block[..block.len() - 2]).into_owned();
                if text.trim().is_empty() {
                    continue;
                }
                return Some(parse_frame(&text));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) => return None,
                Err(error) => panic!("reading the event stream failed: {error}"),
            }
        }
    }

    /// The next frame, failing if none arrives within [`EVENT_TIMEOUT`].
    async fn expect_frame(&mut self) -> SseFrame {
        tokio::time::timeout(EVENT_TIMEOUT, self.next_frame())
            .await
            .expect("an SSE frame should arrive in time")
            .expect("the stream should not end yet")
    }

    /// The next frame named `event`, skipping snapshot, keepalives and other
    /// events.
    async fn next_event(&mut self, event: &str) -> SseFrame {
        loop {
            let frame = self.expect_frame().await;
            if frame.event.as_deref() == Some(event) {
                return frame;
            }
        }
    }
}

/// The byte position of the `\n\n` (or `\r\n\r\n`) that ends an SSE block.
fn find_blank_line(buffer: &[u8]) -> Option<usize> {
    buffer.windows(2).position(|window| window == b"\n\n")
}

/// Parses one SSE block's `event`, `data`, `retry` or comment line.
fn parse_frame(block: &str) -> SseFrame {
    let mut frame = SseFrame::default();
    for line in block.split('\n') {
        let line = line.trim_end_matches('\r');
        if let Some(comment) = line.strip_prefix(':') {
            frame.comment = Some(comment.trim().to_string());
        } else if let Some(value) = line.strip_prefix("event:") {
            frame.event = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("data:") {
            frame.data = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("retry:") {
            frame.retry = Some(value.trim().to_string());
        }
    }
    frame
}

// ---- the receive helpers (the shape the api_receive suite uses) ------------

/// Pairs a Companion App Device through `POST /api/pair` (Approval off) and
/// returns its `device_id` and the one-time `device_token`.
async fn pair_companion(host: &TestHost, device_name: &str) -> (String, String) {
    let response = host
        .client()
        .post(format!("{}/api/pair", host.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_name": device_name,
            "model": device_name,
        }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(
        response.status().as_u16(),
        200,
        "the Companion App pairs immediately with Approval off"
    );
    let body: Value = response.json().await.expect("the pair body is JSON");
    let device_id = body["device"]["device_id"]
        .as_str()
        .expect("the pair body carries a device_id")
        .to_string();
    let device_token = body["device_token"]
        .as_str()
        .expect("a new Companion Device is minted a device_token")
        .to_string();
    (device_id, device_token)
}

/// The JSON body of `POST /api/receive` (docs/host-api.md Â§6.3).
fn receive_body(name: &str, size: u64, modified_ms: u64) -> Value {
    serde_json::json!({
        "name": name,
        "size": size,
        "modified_ms": modified_ms,
    })
}

/// Sends `POST /api/receive` with the cookie jar's Session.
async fn post_receive(host: &TestHost, body: &Value) -> (u16, Value) {
    let response = host
        .client()
        .post(format!("{}/api/receive", host.url()))
        .json(body)
        .send()
        .await
        .expect("POST /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the receive body is JSON");
    (status, json)
}

/// Percent-encodes one query value the way the contract's examples spell them.
fn encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Sends `GET /api/receive/resume` with the cookie jar's Session.
async fn resume_query(host: &TestHost, name: &str, size: u64, modified_ms: u64) -> (u16, Value) {
    let query = format!(
        "name={}&size={size}&modified_ms={modified_ms}",
        encode_component(name)
    );
    let response = host
        .client()
        .get(format!("{}/api/receive/resume?{query}", host.url()))
        .send()
        .await
        .expect("GET /api/receive/resume reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the resume body is JSON");
    (status, json)
}

/// `PUT /api/receive/{transfer_id}` at the exact offset.
async fn put_at(host: &TestHost, transfer_id: &str, offset: u64, body: &[u8]) -> (u16, Value) {
    let response = host
        .client()
        .put(format!("{}/api/receive/{transfer_id}", host.url()))
        .header("content-type", "application/octet-stream")
        .header("x-transfer-offset", offset.to_string())
        .body(body.to_vec())
        .send()
        .await
        .expect("PUT /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the PUT body is JSON");
    (status, json)
}

/// Every regular file under `root`, recursively.
fn files_under(root: &std::path::Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else if path.is_file() {
            found.push(path);
        }
    }
    found
}

/// The one file under `root` whose content is exactly `bytes` â€” a filesystem
/// fact, without naming the Host's internal layout.
fn file_holding(root: &std::path::Path, bytes: &[u8]) -> Option<PathBuf> {
    files_under(root)
        .into_iter()
        .find(|path| std::fs::read(path).is_ok_and(|content| content == bytes))
}

/// A deterministic payload: `len` bytes, each `seed` advanced by its index.
fn payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add(index as u8))
        .collect()
}

// ---- the tests --------------------------------------------------------------

/// Issue #130, criterion 1: a Stop aborts a running `host_to_device` download.
/// The in-flight response ends before its promised bytes, no byte of it arrives
/// afterwards, and the Transfer row's byte count never advances again (the row
/// is gone from the control face for good).
#[tokio::test]
async fn stop_aborts_a_running_download_and_counts_no_more_bytes() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // Start the download, read part of it, and observe the running row.
    let mut raw = fixture.raw_get("big.bin").await;
    assert_eq!(raw.status, 200, "a full download is 200");
    let mut head = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut head)
        .await
        .expect("the body starts");
    let transfers = fixture.host.transfers();
    assert_eq!(
        transfers.len(),
        1,
        "the running download is one Transfer row"
    );
    assert_eq!(transfers[0].state, "running");

    fixture.host.stop().await;

    // The aborted response ends before its promised bytes...
    let mut received = PARTIAL_READ as u64;
    let mut chunk = vec![0u8; PARTIAL_READ];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(2), raw.stream.read(&mut chunk)).await;
        match read {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(count)) => received += count as u64,
        }
    }
    assert!(
        received < raw.content_length,
        "an aborted download ends before its promised bytes: \
         received {received} of {}",
        raw.content_length
    );

    // ...and counts no more bytes afterwards: the connection stays ended
    // through a quiet window.
    tokio::time::sleep(QUIET).await;
    match tokio::time::timeout(QUIET, raw.stream.read(&mut chunk)).await {
        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => {}
        Ok(Ok(count)) => panic!("{count} more bytes arrived after the Stop"),
    }

    // The control face reports no Transfers â€” the aborted row's byte count
    // cannot advance â€” and none reappear.
    assert!(
        fixture.host.transfers().is_empty(),
        "the aborted Transfer is gone from the control face"
    );
    tokio::time::sleep(QUIET).await;
    assert!(
        fixture.host.transfers().is_empty(),
        "the aborted Transfer does not reappear, got: {:?}",
        fixture.host.transfers()
    );
}

/// Issue #130, criterion 2: a Stop keeps the `device_to_host` Partial â€” the
/// `.part` file and its sidecar â€” on disk, and a fresh Session after the next
/// Start resumes the receive at the held byte count rather than from zero,
/// then finalizes on a size match.
#[tokio::test]
async fn stop_keeps_the_partial_and_the_next_start_resumes_it_at_the_held_bytes() {
    let mut host = TestHost::new();
    let receive_folder = host.receive_folder().to_path_buf();
    host.set_receive_folder(Some(&receive_folder))
        .expect("setting the Receive Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    let (device_id, device_token) = pair_companion(&host, "Pixel 6a").await;

    let size = 30u64;
    let modified = 1730000000000u64;
    let all = payload(30, 5);
    let prefix = all[..12].to_vec();
    let rest = all[12..].to_vec();

    let (status, opened) = post_receive(&host, &receive_body("clip.mp4", size, modified)).await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    let final_name = opened["final_name"]
        .as_str()
        .expect("a final_name")
        .to_string();

    // The first 12 bytes are held; the connection is still open when the Stop
    // lands.
    let (status, body) = put_at(&host, &transfer_id, 0, &prefix).await;
    assert_eq!(status, 200);
    assert_eq!(body["bytes"], 12);

    host.stop().await;

    // The Partial survives the Stop on disk: the file holding the sent bytes
    // and its sidecar (the one other file under the Receive Folder).
    let part = file_holding(&receive_folder, &prefix)
        .expect("the Partial file holds the sent bytes after the Stop");
    let files = files_under(&receive_folder);
    assert_eq!(
        files.len(),
        2,
        "exactly the Partial and its sidecar survive the Stop, got: {files:?}"
    );
    assert!(
        files.contains(&part),
        "the held-bytes file is one of the survivors, got: {files:?}"
    );

    // A fresh Session after the next Start: the Device Token signs the same
    // Device back in.
    host.start().await;
    let response = host
        .client()
        .post(format!("{}/api/session", host.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_token": device_token,
        }))
        .send()
        .await
        .expect("POST /api/session reaches the Host");
    assert_eq!(
        response.status().as_u16(),
        200,
        "the Device Token signs in on the new run"
    );
    let session: Value = response.json().await.expect("the session body is JSON");
    assert_eq!(session["device"]["device_id"], device_id);

    // The resume query reports the bytes held â€” not zero.
    let (status, query) = resume_query(&host, "clip.mp4", size, modified).await;
    assert_eq!(status, 200);
    assert_eq!(query["match"]["transfer_id"], transfer_id);
    assert_eq!(
        query["match"]["bytes"], 12,
        "the resume reports the held bytes, not from zero"
    );

    // POST re-opens the Partial at the held bytes, and the PUT at the sidecar's
    // offset finishes the Transfer.
    let (status, resumed) = post_receive(&host, &receive_body("clip.mp4", size, modified)).await;
    assert_eq!(status, 200, "the Partial re-opens after the Stop");
    assert_eq!(resumed["transfer_id"], transfer_id);
    assert_eq!(resumed["bytes"], 12);
    assert_eq!(resumed["state"], "running");

    let (status, body) = put_at(&host, &transfer_id, 12, &rest).await;
    assert_eq!(status, 200, "the resumed PUT finishes: {body}");
    assert_eq!(body["state"], "done");
    assert_eq!(body["bytes"], size);

    // The Transfer succeeded only on the size match.
    let finished =
        std::fs::read(receive_folder.join(&final_name)).expect("the finished file reads");
    assert_eq!(finished, all, "the bytes survived the Stop in order");
    assert_eq!(finished.len() as u64, size, "the file's length equals size");

    host.stop().await;
}

/// Issue #130, criterion 3: an open Progress Feed stream receives
/// `session.ended` with `host_stopped` and no later `transfer` or `progress`
/// event, then the stream closes.
#[tokio::test]
async fn stop_ends_an_open_feed_with_host_stopped_and_no_later_transfer_or_progress() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    // A short coalescing interval keeps the "no event" window bounded while
    // giving any late tick a chance to land.
    fixture.host.set_feed_timings(250, 50);

    let mut reader = SseReader::open(fixture.host.client(), &fixture.host.url()).await;
    let _retry = reader.expect_frame().await;
    let _snapshot = reader.expect_frame().await;

    // The download is live on the feed: its opening `transfer` event arrives.
    let mut raw = fixture.raw_get("big.bin").await;
    assert_eq!(raw.status, 200);
    let _transfer = reader.next_event("transfer").await;
    let mut head = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut head)
        .await
        .expect("the body starts");

    fixture.host.stop().await;

    // The stream carries `session.ended` with `host_stopped`...
    let ended = reader.next_event("session.ended").await;
    assert_eq!(
        ended.json()["reason"].as_str(),
        Some("host_stopped"),
        "the event names the contract's reason"
    );

    // ...and no `transfer` or `progress` event after it, then the stream
    // closes.
    let mut late = 0;
    let mut ended_seen = 0;
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some(frame) = reader.next_frame().await {
            match frame.event.as_deref() {
                Some("session.ended") => ended_seen += 1,
                Some("transfer") | Some("progress") => late += 1,
                _ => {}
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "the feed stream should end after host_stopped"
    );
    assert_eq!(
        late, 0,
        "no transfer or progress event follows host_stopped"
    );
    assert_eq!(ended_seen, 0, "session.ended is delivered exactly once");
}

/// Issue #130, criterion 4: after a Stop the control face lists no Transfers
/// (both directions), and the next Start never resurrects a stale row.
#[tokio::test]
async fn stop_clears_the_listing_and_a_restart_resurrects_no_rows() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // A running host_to_device download...
    let mut raw = fixture.raw_get("big.bin").await;
    assert_eq!(raw.status, 200);
    let mut head = vec![0u8; PARTIAL_READ];
    raw.stream
        .read_exact(&mut head)
        .await
        .expect("the body starts");

    // ...and a device_to_host receive, paired as a Companion App Device on the
    // second client's jar.
    let second = fixture.host.second_client();
    let pair = second
        .post(format!("{}/api/pair", fixture.host.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_name": "Pixel 7",
            "model": "Pixel 7",
        }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(pair.status().as_u16(), 200);
    let (status, opened) = post_receive_with(
        second,
        &fixture.host.url(),
        &receive_body("shot.jpg", 64, 1730000000000),
    )
    .await;
    assert_eq!(status, 201);
    let receive_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    assert!(!receive_id.is_empty());

    // Both rows are live before the Stop.
    let before = fixture.listed_transfers(fixture.host.client()).await;
    assert_eq!(before.len(), 1, "the download is listed, got: {before:?}");
    let control = fixture.host.transfers();
    assert_eq!(
        control.len(),
        2,
        "the control face reports both rows, got: {control:?}"
    );

    fixture.host.stop().await;

    // After the Stop: no Transfers on the control face, in either direction.
    assert!(
        fixture.host.transfers().is_empty(),
        "the control face lists no Transfers after the Stop"
    );

    // The next Start resurrects no stale row: a fresh Web Client Session sees
    // an empty listing on the network face, and the control face stays empty.
    fixture.host.start().await;
    let response = fixture
        .host
        .client()
        .post(format!("{}/api/pair", fixture.host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("POST /api/pair reaches the restarted Host");
    assert_eq!(response.status().as_u16(), 200);
    let listed = fixture.listed_transfers(fixture.host.client()).await;
    assert!(
        listed.is_empty(),
        "the restart lists no Transfers, got: {listed:?}"
    );
    assert!(
        fixture.host.transfers().is_empty(),
        "the control face lists no Transfers after the restart"
    );

    fixture.host.stop().await;
}

/// `POST /api/receive` through a specific cookie jar (the second client's).
async fn post_receive_with(client: &reqwest::Client, url: &str, body: &Value) -> (u16, Value) {
    let response = client
        .post(format!("{url}/api/receive"))
        .json(body)
        .send()
        .await
        .expect("POST /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the receive body is JSON");
    (status, json)
}
