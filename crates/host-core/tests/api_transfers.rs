//! Seam 1: `host_to_device` Transfer records for file downloads (issue #88),
//! driven in-process through a cookie-jar HTTP client, raw TCP connections and
//! the control face. Assertions are on status codes, payload bytes and Transfer
//! state via the control face, never on the Host's internals.

mod harness;

use std::path::PathBuf;

use harness::TestHost;
use serde_json::Value;
use tokio::io::AsyncReadExt;

/// The size of the downloaded file: large enough that the Host cannot finish
/// writing it into kernel socket buffers while the test reads only part of it,
/// so a mid-stream Transfer is observably `running` with partial `bytes`.
const DOWNLOAD_SIZE: usize = 8 * 1024 * 1024;
/// How many body bytes the test reads before pausing on the connection.
const PARTIAL_READ: usize = 16 * 1024;

/// A raw HTTP/1.1 response head, parsed, with the body left unread on the
/// stream so the test controls exactly how much it reads — and when it drops.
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

    /// The paired Web Client's `device_id`, read from the control face.
    fn paired_device_id(&self) -> String {
        self.host
            .connected_devices()
            .into_iter()
            .next()
            .expect("the paired Web Client is connected")
            .device_id
    }

    /// Writes `contents` to `name` under the Shared Folder.
    fn write(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, contents).expect("the file should be written");
        path
    }

    /// Sends a raw HTTP/1.1 `GET` carrying the Session cookie, reads the
    /// response head byte by byte (so no body byte is pulled past it), and
    /// returns it with the unread body stream. `Connection: close` makes the
    /// Host close the connection when the body ends, so a full read sees EOF.
    async fn raw_get(&self, name: &str, range: Option<&str>) -> RawResponse {
        self.raw(name, "GET", range, Some(&self.session_cookie))
            .await
    }

    /// Sends a raw HTTP/1.1 request with an explicit method, range and
    /// (optional) cookie — the cookie-less and `HEAD` shapes the issue #88
    /// acceptance criteria need — and reads the response head byte by byte.
    async fn raw(
        &self,
        name: &str,
        method: &str,
        range: Option<&str>,
        cookie: Option<&str>,
    ) -> RawResponse {
        use tokio::io::AsyncWriteExt;

        let addr = self.host.url().trim_start_matches("http://").to_string();
        let mut stream = tokio::net::TcpStream::connect(&addr)
            .await
            .expect("the Host is listening");
        let cookie_header = match cookie {
            Some(cookie) => format!("Cookie: {cookie}\r\n"),
            None => String::new(),
        };
        let mut request = format!(
            "{method} /api/files/{root_id}/{name} HTTP/1.1\r\n\
             Host: {addr}\r\n{cookie_header}Connection: close\r\n",
            method = method,
            root_id = self.root_id,
            name = name,
            addr = addr,
        );
        if let Some(range) = range {
            request.push_str(&format!("Range: {range}\r\n"));
        }
        request.push_str("\r\n");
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
}

/// The one Transfer row the control face reports, failing with all rows when
/// there is not exactly one.
fn only_transfer(fixture: &Fixture) -> host_core::TransferRecord {
    let transfers = fixture.host.transfers();
    assert_eq!(
        transfers.len(),
        1,
        "the control face reports exactly one Transfer, got: {transfers:?}"
    );
    transfers.into_iter().next().expect("one Transfer row")
}

/// Polls the control face until the one Transfer row satisfies `predicate`, or
/// fails after `timeout`: the Host settles a dropped connection asynchronously,
/// on its own runtime's worker threads, so the row's new state is observed a
/// beat later (issue #88).
async fn wait_for_transfer(
    fixture: &Fixture,
    predicate: impl Fn(&host_core::TransferRecord) -> bool,
    timeout: std::time::Duration,
) -> host_core::TransferRecord {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let transfer = only_transfer(fixture);
        if predicate(&transfer) {
            return transfer;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("the Transfer did not settle within {timeout:?}: {transfer:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_get_download_is_a_running_transfer_that_completes() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);
    let device_id = fixture.paired_device_id();

    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    assert_eq!(
        response.content_length, DOWNLOAD_SIZE as u64,
        "the download promises the whole file"
    );

    // Read part of the body, then pause on the connection: the Host is still
    // writing, so the Transfer is `running` with `bytes` grown to what it has
    // written so far — never the promised size, because backpressure stops the
    // Host once the client stops reading.
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    assert_eq!(
        &read_so_far[..],
        &contents[..PARTIAL_READ],
        "the body is the file's bytes"
    );

    let transfer = only_transfer(&fixture);
    assert_eq!(
        transfer.direction, "host_to_device",
        "the download direction"
    );
    assert_eq!(transfer.name, "big.bin", "the Transfer names the file");
    assert_eq!(
        transfer.size, DOWNLOAD_SIZE as u64,
        "the Transfer knows the size"
    );
    assert_eq!(
        transfer.state, "running",
        "the response is still being written"
    );
    assert_eq!(transfer.reason, None, "a running Transfer has no reason");
    assert_eq!(
        transfer.device_id, device_id,
        "the Transfer belongs to the Device"
    );
    assert!(
        transfer.bytes >= PARTIAL_READ as u64 && transfer.bytes < DOWNLOAD_SIZE as u64,
        "bytes grew to what the Host has written so far, got {}",
        transfer.bytes
    );

    // Finish the download: the Transfer is `done` when the last byte is
    // written, and `bytes` ends at the file's size.
    let mut rest = vec![0u8; DOWNLOAD_SIZE - PARTIAL_READ];
    response
        .stream
        .read_exact(&mut rest)
        .await
        .expect("the rest of the body arrives");
    assert_eq!(
        &rest[..],
        &contents[PARTIAL_READ..],
        "the whole file is served"
    );

    let transfer = only_transfer(&fixture);
    assert_eq!(transfer.state, "done", "the last byte was written");
    assert_eq!(
        transfer.bytes, DOWNLOAD_SIZE as u64,
        "bytes ends at the size"
    );
    assert_eq!(transfer.reason, None, "a done Transfer has no reason");

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_dropped_connection_pauses_the_transfer() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);
    let device_id = fixture.paired_device_id();

    // Read part of the body, then drop the connection mid-response: the Host
    // notices and pauses the Transfer with `device_offline`, freeing its slot
    // (issue #88, docs/host-api.md §8.1).
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    drop(response.stream);

    let transfer = wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "paused",
        std::time::Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        transfer.reason,
        Some("device_offline"),
        "a dropped connection pauses the row"
    );
    assert_eq!(
        transfer.direction, "host_to_device",
        "the download direction"
    );
    assert_eq!(transfer.name, "big.bin", "the Transfer names the file");
    assert_eq!(
        transfer.size, DOWNLOAD_SIZE as u64,
        "the Transfer knows the size"
    );
    assert_eq!(
        transfer.device_id, device_id,
        "the Transfer belongs to the Device"
    );
    assert!(
        transfer.bytes >= PARTIAL_READ as u64 && transfer.bytes < DOWNLOAD_SIZE as u64,
        "a paused Transfer keeps the bytes written so far, got {}",
        transfer.bytes
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_range_request_continues_the_paused_transfer() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);
    let device_id = fixture.paired_device_id();
    let range_start = 16 * 1024;
    let range = format!("bytes={range_start}-");

    // Drop mid-response, as the pause test does, so the row waits `paused`.
    let mut first = fixture.raw_get("big.bin", None).await;
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    first
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    drop(first.stream);
    let paused = wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "paused",
        std::time::Duration::from_secs(2),
    )
    .await;

    // A `Range` request for the same file and the same Session continues the
    // same row: the `transfer_id` is unchanged, `bytes` continues from the
    // requested offset, and the row runs to `done` (issue #88,
    // docs/host-api.md §5.3).
    let mut response = fixture.raw_get("big.bin", Some(&range)).await;
    assert_eq!(response.status, 206, "the resumed request is 206");
    assert_eq!(
        response.content_length,
        (DOWNLOAD_SIZE - range_start) as u64,
        "the resumed request serves from the offset to the end"
    );

    let mut body = Vec::new();
    response
        .stream
        .read_to_end(&mut body)
        .await
        .expect("the body arrives");
    assert_eq!(
        body.len(),
        DOWNLOAD_SIZE - range_start,
        "the body is the resumed tail of the file"
    );

    let transfer = only_transfer(&fixture);
    assert_eq!(
        transfer.transfer_id, paused.transfer_id,
        "the resumed request continues the same Transfer row"
    );
    assert_eq!(transfer.state, "done", "the resumed download completed");
    assert_eq!(
        transfer.bytes, DOWNLOAD_SIZE as u64,
        "bytes ends at the size after the resume"
    );
    assert_eq!(
        transfer.direction, "host_to_device",
        "the download direction"
    );
    assert_eq!(transfer.name, "big.bin", "the Transfer names the file");
    assert_eq!(
        transfer.size, DOWNLOAD_SIZE as u64,
        "the Transfer knows the size"
    );
    assert_eq!(transfer.reason, None, "a done Transfer has no reason");
    assert_eq!(
        transfer.device_id, device_id,
        "the Transfer belongs to the Device"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_changed_source_starts_a_new_transfer_row() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    let range_start = 16 * 1024;
    let range = format!("bytes={range_start}-");

    // Drop mid-response so the row waits `paused`, as a real download would.
    let mut first = fixture.raw_get("big.bin", None).await;
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    first
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    drop(first.stream);
    let paused = wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "paused",
        std::time::Duration::from_secs(2),
    )
    .await;
    let paused_id = paused.transfer_id.clone();

    // The source changed size: a `Range` request for the same file and the
    // same Session starts a new row with a new `transfer_id` instead of
    // continuing the paused one (issue #88, docs/host-api.md §5.3).
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE + 1]);
    let mut response = fixture.raw_get("big.bin", Some(&range)).await;
    assert_eq!(response.status, 206, "the new row serves the range");
    let mut body = Vec::new();
    response
        .stream
        .read_to_end(&mut body)
        .await
        .expect("the body arrives");
    assert_eq!(
        body.len(),
        DOWNLOAD_SIZE + 1 - range_start,
        "the body is the resumed tail of the changed file"
    );
    let rows = fixture.host.transfers();
    let second = rows
        .iter()
        .find(|row| row.transfer_id != paused_id)
        .unwrap_or_else(|| panic!("the changed source started a new row, got: {rows:?}"))
        .clone();
    assert_ne!(
        second.transfer_id, paused_id,
        "the changed source started a new row, not a continuation"
    );
    assert_eq!(second.state, "done", "the changed file downloaded");
    assert_eq!(
        second.size,
        (DOWNLOAD_SIZE + 1) as u64,
        "the new row knows the new size"
    );
    assert_eq!(
        second.bytes,
        (DOWNLOAD_SIZE + 1) as u64,
        "the new row counted every byte"
    );
    assert_eq!(second.name, "big.bin", "the new row names the file");

    // The source changed only its modified time (same size, rewritten): the
    // paused row's modified time no longer matches, so this starts a new row
    // too (issue #88).
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    let mut response = fixture.raw_get("big.bin", Some(&range)).await;
    assert_eq!(
        response.status, 206,
        "the modified-time change serves the range"
    );
    let mut body = Vec::new();
    response
        .stream
        .read_to_end(&mut body)
        .await
        .expect("the body arrives");
    assert_eq!(
        body.len(),
        DOWNLOAD_SIZE - range_start,
        "the body is the resumed tail of the rewritten file"
    );

    let rows = fixture.host.transfers();
    assert_eq!(
        rows.len(),
        3,
        "each changed source started a new row, got: {rows:?}"
    );
    let by_id = |transfer_id: &str| {
        rows.iter()
            .find(|row| row.transfer_id == transfer_id)
            .unwrap_or_else(|| panic!("no Transfer row with id {transfer_id}, got: {rows:?}"))
    };
    let old = by_id(&paused_id);
    assert_eq!(
        old.state, "paused",
        "the size change leaves the paused row behind"
    );
    assert_eq!(
        old.reason,
        Some("device_offline"),
        "the paused row keeps its reason"
    );
    assert_eq!(
        old.size, DOWNLOAD_SIZE as u64,
        "the paused row keeps the size it recorded"
    );
    let newest = rows
        .iter()
        .find(|row| row.transfer_id != paused_id && row.transfer_id != second.transfer_id)
        .unwrap_or_else(|| panic!("the modified-time change started a new row, got: {rows:?}"))
        .clone();
    assert_ne!(
        newest.transfer_id, paused_id,
        "the modified-time change did not continue the paused row"
    );
    assert_eq!(
        newest.state, "done",
        "the modified-time change started a new row that downloaded"
    );
    assert_eq!(
        newest.size, DOWNLOAD_SIZE as u64,
        "the new row knows the size"
    );
    assert_eq!(
        newest.bytes, DOWNLOAD_SIZE as u64,
        "the new row counted every byte"
    );
    assert_eq!(newest.name, "big.bin", "the new row names the file");

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_source_that_changes_mid_response_fails_the_transfer() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    let device_id = fixture.paired_device_id();

    // Read part of the body, then rewrite the source while the response is
    // still open: every write is an opportunity for the Host to re-check the
    // source, and a mismatch fails the Transfer with `source_changed` and
    // aborts the response (issue #88, docs/host-api.md §5.3).
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    fixture.write("big.bin", &vec![b'y'; DOWNLOAD_SIZE / 4]);

    // Keep reading: the aborted response ends before the promised bytes,
    // with an error or a short end of stream.
    let mut received = 0u64;
    let mut chunk = vec![0u8; PARTIAL_READ];
    while received < response.content_length {
        match response.stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => received += n as u64,
        }
    }
    assert!(
        received < response.content_length,
        "the rewritten source aborted the response before the promised bytes, got {received} of {}",
        response.content_length
    );

    let transfer = wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "failed",
        std::time::Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        transfer.reason,
        Some("source_changed"),
        "the mid-response change fails the row"
    );
    assert_eq!(
        transfer.direction, "host_to_device",
        "the download direction"
    );
    assert_eq!(transfer.name, "big.bin", "the Transfer names the file");
    assert_eq!(
        transfer.size, DOWNLOAD_SIZE as u64,
        "the row keeps the size it recorded"
    );
    assert_eq!(
        transfer.device_id, device_id,
        "the Transfer belongs to the Device"
    );
    assert!(
        transfer.bytes >= PARTIAL_READ as u64 && transfer.bytes < DOWNLOAD_SIZE as u64,
        "a failed Transfer keeps the bytes written so far, got {}",
        transfer.bytes
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn cancelling_a_running_download_cancels_the_row_and_clears_the_listing() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);

    // Pause mid-body so the Transfer is observably `running`.
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    let running = only_transfer(&fixture);
    assert_eq!(
        running.state, "running",
        "the response is still being written"
    );

    // The control face cancels the running download (issue #119, docs/spec.md
    // 55, docs/host-api.md §9.3).
    fixture
        .host
        .cancel_transfer(&running.transfer_id)
        .expect("a running download is cancellable");

    let cancelled = only_transfer(&fixture);
    assert_eq!(
        cancelled.transfer_id, running.transfer_id,
        "the same row is cancelled"
    );
    assert_eq!(cancelled.state, "cancelled", "the row is cancelled");
    assert_eq!(
        cancelled.reason,
        Some("cancelled_by_user"),
        "the cancel reason is the Host user"
    );
    assert_eq!(
        cancelled.size, DOWNLOAD_SIZE as u64,
        "the row keeps the size it recorded"
    );
    assert!(
        cancelled.bytes >= PARTIAL_READ as u64 && cancelled.bytes < DOWNLOAD_SIZE as u64,
        "a cancelled Transfer keeps the bytes written so far, got {}",
        cancelled.bytes
    );
    assert_eq!(
        cancelled.direction, "host_to_device",
        "the download direction"
    );
    assert_eq!(cancelled.name, "big.bin", "the Transfer names the file");

    // `cancelled` is terminal: it leaves `GET /api/transfers` (docs/host-api.md
    // §8.1) while the control face still reports the row, exactly like `done`.
    let (status, cache, body) = get_transfers(&fixture, fixture.host.client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    assert_eq!(
        cache.as_deref(),
        Some("no-store"),
        "the listing is never cached"
    );
    assert!(
        transfers_array(&body).is_empty(),
        "a cancelled Transfer leaves the listing, got: {body}"
    );
    assert_eq!(
        fixture.host.transfers().len(),
        1,
        "the registry keeps the cancelled row for the control face"
    );

    drop(response.stream);
    fixture.host.stop().await;
}

#[tokio::test]
async fn a_cancelled_download_ends_its_response_before_the_promised_bytes() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    assert_eq!(
        response.content_length, DOWNLOAD_SIZE as u64,
        "the response promises the whole file"
    );
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    let running = only_transfer(&fixture);

    fixture
        .host
        .cancel_transfer(&running.transfer_id)
        .expect("a running download is cancellable");
    let cancelled = only_transfer(&fixture);

    // The body stops at its next poll: the response ends before the bytes it
    // promised, like the `source_changed` abort (issue #119, docs/host-api.md
    // §9.3), and no further byte is counted.
    let mut received = 0u64;
    let mut chunk = vec![0u8; PARTIAL_READ];
    while received < response.content_length {
        match response.stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => received += n as u64,
        }
    }
    assert!(
        received < response.content_length,
        "a cancelled download ends before its promised bytes, got {received} of {}",
        response.content_length
    );
    let after = only_transfer(&fixture);
    assert_eq!(
        after.bytes, cancelled.bytes,
        "a cancelled Transfer counts no further bytes"
    );
    assert_eq!(
        after.state, "cancelled",
        "the dropped response must not pause a cancelled row"
    );
    assert_eq!(
        after.reason,
        Some("cancelled_by_user"),
        "the cancel reason survives the body's drop"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn cancelling_a_done_transfer_is_closed_and_leaves_it_alone() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // Finish a whole download: the row is `done`.
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut body = Vec::new();
    response
        .stream
        .read_to_end(&mut body)
        .await
        .expect("the whole body arrives");
    assert_eq!(body.len(), DOWNLOAD_SIZE, "the whole file is served");
    let done = only_transfer(&fixture);
    assert_eq!(done.state, "done", "the last byte was written");

    // A completed Transfer is not cancellable: the control face answers the
    // typed closed error and never turns the row into `cancelled` (issue #119).
    assert_eq!(
        fixture.host.cancel_transfer(&done.transfer_id),
        Err(host_core::TransferActionError::Closed),
        "a done Transfer is not cancellable"
    );
    let unchanged = only_transfer(&fixture);
    assert_eq!(
        unchanged, done,
        "a refused cancel changes nothing about the done row"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn cancelling_twice_is_closed_the_second_time() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    let mut response = fixture.raw_get("big.bin", None).await;
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    let running = only_transfer(&fixture);

    fixture
        .host
        .cancel_transfer(&running.transfer_id)
        .expect("the first cancel succeeds");
    let cancelled = only_transfer(&fixture);
    assert_eq!(cancelled.state, "cancelled");

    // The row is terminal now: the second cancel is the typed closed error and
    // the row is untouched (issue #119).
    assert_eq!(
        fixture.host.cancel_transfer(&running.transfer_id),
        Err(host_core::TransferActionError::Closed),
        "a second cancel is a closed Transfer"
    );
    assert_eq!(
        only_transfer(&fixture),
        cancelled,
        "the second cancel changes nothing"
    );

    drop(response.stream);
    fixture.host.stop().await;
}

#[tokio::test]
async fn cancelling_an_unknown_transfer_is_not_found() {
    let mut fixture = Fixture::start().await;

    assert_eq!(
        fixture.host.cancel_transfer("t_unknown"),
        Err(host_core::TransferActionError::NotFound),
        "an unknown Transfer id is a typed not-found error, never a panic"
    );
    assert!(
        fixture.host.transfers().is_empty(),
        "a refused cancel starts no row, got: {:?}",
        fixture.host.transfers()
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn cancelling_a_paused_transfer_is_not_cancellable() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // Drop the connection mid-response: the row settles `paused`.
    let mut response = fixture.raw_get("big.bin", None).await;
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    drop(response.stream);
    let paused = wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "paused",
        std::time::Duration::from_secs(2),
    )
    .await;

    // Only a `running` Transfer is cancellable: a paused row waits for its
    // Device to resume it (issue #119).
    assert_eq!(
        fixture.host.cancel_transfer(&paused.transfer_id),
        Err(host_core::TransferActionError::NotCancellable),
        "a paused Transfer is not cancellable"
    );
    assert_eq!(
        only_transfer(&fixture),
        paused,
        "the refused cancel leaves the paused row as it was"
    );

    fixture.host.stop().await;
}

/// Waits until the control face reports a row created after `before` rows
/// existed, returning its `transfer_id`: a download's row appears before its
/// response head is written, so a test can address it while the body streams.
async fn wait_for_new_row(fixture: &Fixture, before: usize) -> String {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let rows = fixture.host.transfers();
        if rows.len() > before {
            return rows[before].transfer_id.clone();
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("no new Transfer row appeared: {rows:?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
}

#[tokio::test]
async fn a_cancel_racing_completion_yields_exactly_one_outcome() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // Repeat the race so both orders are exercised: the cancel either reaches
    // the row while it is `running` or only after it completed. Whichever wins,
    // the Transfer ends in exactly one terminal state and only that state is
    // reported — never both, and never `cancelled` over `done` (issue #119).
    for attempt in 0..6 {
        let before = fixture.host.transfers().len();
        let url = format!(
            "{}/api/files/{}/big.bin",
            fixture.host.url(),
            fixture.root_id
        );
        let client = fixture.host.client().clone();
        let download = tokio::spawn(async move {
            match client.get(url).send().await {
                Ok(response) => response.bytes().await.map(|bytes| bytes.len()),
                Err(error) => Err(error),
            }
        });

        let transfer_id = wait_for_new_row(&fixture, before).await;
        let cancelled = fixture.host.cancel_transfer(&transfer_id);
        let delivered = download.await.expect("the download task finishes");
        let row = fixture
            .host
            .transfers()
            .into_iter()
            .find(|row| row.transfer_id == transfer_id)
            .unwrap_or_else(|| panic!("the row for {transfer_id} is still reported"));

        assert!(
            row.state == "done" || row.state == "cancelled",
            "attempt {attempt}: the row settles in one terminal state, got: {row:?}"
        );
        match cancelled {
            Ok(()) => {
                assert_eq!(
                    row.state, "cancelled",
                    "attempt {attempt}: a winning cancel settles the row cancelled"
                );
                assert_eq!(
                    row.reason,
                    Some("cancelled_by_user"),
                    "attempt {attempt}: the cancelled row carries the cancel reason"
                );
                assert!(
                    match &delivered {
                        Ok(len) => *len < DOWNLOAD_SIZE,
                        Err(_) => true,
                    },
                    "attempt {attempt}: a cancelled response delivers less than it promised, got {delivered:?}"
                );
            }
            Err(host_core::TransferActionError::Closed) => {
                assert_eq!(
                    row.state, "done",
                    "attempt {attempt}: a cancel that lost the race leaves a done row"
                );
                assert_eq!(
                    row.reason, None,
                    "attempt {attempt}: a done row has no reason"
                );
                assert_eq!(
                    delivered.ok(),
                    Some(DOWNLOAD_SIZE),
                    "attempt {attempt}: a done response delivered the whole file"
                );
            }
            Err(other) => panic!("attempt {attempt}: unexpected cancel error: {other:?}"),
        }
    }

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_head_request_starts_no_transfer() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // `HEAD` answers the same headers with no body and starts no Transfer
    // (issue #88, docs/host-api.md §5.3).
    let head = fixture
        .raw("big.bin", "HEAD", None, Some(&fixture.session_cookie))
        .await;
    assert_eq!(head.status, 200, "HEAD on an existing file is 200");
    assert_eq!(
        head.content_length, DOWNLOAD_SIZE as u64,
        "HEAD still reports the file's size"
    );
    assert!(
        fixture.host.transfers().is_empty(),
        "HEAD starts no Transfer, got: {:?}",
        fixture.host.transfers()
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_get_without_a_live_session_starts_no_transfer() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // A `GET` with no live Session is still 401 `session_required` and
    // creates no Transfer row (issue #88, acceptance criteria).
    let mut response = fixture.raw("big.bin", "GET", None, None).await;
    assert_eq!(
        response.status, 401,
        "a request without a Session cookie is 401"
    );
    let mut body = Vec::new();
    response
        .stream
        .read_to_end(&mut body)
        .await
        .expect("the error body arrives");
    let json: Value = serde_json::from_slice(&body).expect("the error body is JSON");
    assert_eq!(
        json["error"]["code"].as_str(),
        Some("session_required"),
        "the body carries the contract's error code"
    );
    assert!(
        fixture.host.transfers().is_empty(),
        "a refused request starts no Transfer, got: {:?}",
        fixture.host.transfers()
    );

    fixture.host.stop().await;
}

/// The eleven fields of the §8.1 Transfer object, the exact set a listing item
/// carries: `final_folder` belongs to the receive responses, never this route.
const TRANSFER_FIELDS: [&str; 11] = [
    "transfer_id",
    "direction",
    "name",
    "final_name",
    "size",
    "bytes",
    "state",
    "reason",
    "device_id",
    "folder_transfer_id",
    "created_ms",
];

/// `GET /api/transfers` through `client`, returning the status, its
/// `Cache-Control` value and the JSON body.
async fn get_transfers(
    fixture: &Fixture,
    client: &reqwest::Client,
) -> (reqwest::StatusCode, Option<String>, Value) {
    let response = client
        .get(format!("{}/api/transfers", fixture.host.url()))
        .send()
        .await
        .expect("GET /api/transfers reaches the Host");
    let status = response.status();
    let cache = response
        .headers()
        .get(reqwest::header::CACHE_CONTROL)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = response
        .json::<Value>()
        .await
        .expect("the transfers listing body is JSON");
    (status, cache, body)
}

/// Asserts one listing item carries exactly the §8.1 fields and no
/// `final_folder` (docs/host-api.md §8.1, §8.2).
fn assert_transfer_object(item: &Value) {
    let object = item
        .as_object()
        .expect("each listing item is a JSON object");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = TRANSFER_FIELDS;
    expected.sort_unstable();
    assert_eq!(
        keys, expected,
        "the item carries exactly the §8.1 fields, with no final_folder"
    );
}

/// The `transfers` array of a listing body.
fn transfers_array(body: &Value) -> &[Value] {
    body["transfers"]
        .as_array()
        .expect("the listing body carries a transfers array")
        .as_slice()
}

#[tokio::test]
async fn a_transfer_listing_requires_a_live_session_and_is_empty_when_idle() {
    let mut fixture = Fixture::start().await;

    // The second client never paired, so it presents no Session cookie: the
    // route is 401 `session_required` (docs/host-api.md §4, §8.2).
    let (status, _, body) = get_transfers(&fixture, fixture.host.second_client()).await;
    assert_eq!(
        status,
        reqwest::StatusCode::UNAUTHORIZED,
        "a listing without a live Session is 401"
    );
    assert_eq!(
        body["error"]["code"].as_str(),
        Some("session_required"),
        "the body carries the contract's error code"
    );

    // A live Session with no Transfers gets an empty array, `no-store`.
    let (status, cache, body) = get_transfers(&fixture, fixture.host.client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    assert_eq!(
        cache.as_deref(),
        Some("no-store"),
        "the listing is never cached"
    );
    assert!(
        transfers_array(&body).is_empty(),
        "nothing has moved yet, got: {body}"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_running_download_is_listed_for_its_session() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    let device_id = fixture.paired_device_id();

    // Pause mid-body so the Host is still writing: the row is `running`.
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");

    let (status, cache, body) = get_transfers(&fixture, fixture.host.client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    assert_eq!(
        cache.as_deref(),
        Some("no-store"),
        "the listing is never cached"
    );
    let transfers = transfers_array(&body);
    assert_eq!(
        transfers.len(),
        1,
        "the running download is the one Transfer, got: {body}"
    );
    let item = &transfers[0];
    assert_transfer_object(item);
    assert_eq!(
        item["direction"].as_str(),
        Some("host_to_device"),
        "the download direction"
    );
    assert_eq!(item["name"].as_str(), Some("big.bin"), "the file's name");
    assert_eq!(
        item["final_name"].as_str(),
        Some("big.bin"),
        "the finished file keeps the name"
    );
    assert_eq!(
        item["size"].as_u64(),
        Some(DOWNLOAD_SIZE as u64),
        "the Transfer knows the size"
    );
    let bytes = item["bytes"]
        .as_u64()
        .expect("a Transfer item carries its byte count");
    assert!(
        bytes >= PARTIAL_READ as u64 && bytes < DOWNLOAD_SIZE as u64,
        "bytes report what the Host has written so far, got {bytes}"
    );
    assert_eq!(
        item["state"].as_str(),
        Some("running"),
        "the response is still being written"
    );
    assert!(item["reason"].is_null(), "a running Transfer has no reason");
    assert_eq!(
        item["device_id"].as_str(),
        Some(device_id.as_str()),
        "the Transfer belongs to the live Session's Device"
    );
    assert!(
        item["folder_transfer_id"].is_null(),
        "a single-file Transfer carries no folder_transfer_id"
    );
    let control = only_transfer(&fixture);
    assert_eq!(
        item["transfer_id"].as_str(),
        Some(control.transfer_id.as_str()),
        "the listing names the row the control face holds"
    );
    assert_eq!(
        item["created_ms"].as_u64(),
        Some(control.created_ms),
        "the listing reports the row's creation time"
    );

    drop(response.stream);
    fixture.host.stop().await;
}

#[tokio::test]
async fn a_paused_download_is_listed_with_device_offline() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // Read part of the body, then drop the connection: the Host pauses the row.
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    drop(response.stream);
    wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "paused",
        std::time::Duration::from_secs(2),
    )
    .await;

    let (status, _, body) = get_transfers(&fixture, fixture.host.client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    let transfers = transfers_array(&body);
    assert_eq!(
        transfers.len(),
        1,
        "a paused Transfer stays listed, got: {body}"
    );
    let item = &transfers[0];
    assert_transfer_object(item);
    assert_eq!(
        item["state"].as_str(),
        Some("paused"),
        "the dropped connection paused the row"
    );
    assert_eq!(
        item["reason"].as_str(),
        Some("device_offline"),
        "the paused reason is the dropped Device"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_source_change_failure_is_listed_with_source_changed() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);

    // Start the download, then rewrite the source mid-response so the Host
    // fails the row with `source_changed` (issue #88, docs/host-api.md §5.3).
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    fixture.write("big.bin", &vec![b'y'; DOWNLOAD_SIZE / 4]);
    let mut received = 0u64;
    let mut chunk = vec![0u8; PARTIAL_READ];
    while received < response.content_length {
        match response.stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => received += n as u64,
        }
    }
    wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "failed",
        std::time::Duration::from_secs(2),
    )
    .await;

    let (status, _, body) = get_transfers(&fixture, fixture.host.client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    let transfers = transfers_array(&body);
    assert_eq!(
        transfers.len(),
        1,
        "a failed Transfer stays listed, got: {body}"
    );
    let item = &transfers[0];
    assert_transfer_object(item);
    assert_eq!(
        item["state"].as_str(),
        Some("failed"),
        "the source change failed the row"
    );
    assert_eq!(
        item["reason"].as_str(),
        Some("source_changed"),
        "the failed reason is the changed source"
    );

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_completed_download_leaves_the_listing_but_stays_on_the_control_face() {
    let mut fixture = Fixture::start().await;
    let contents = vec![b'x'; DOWNLOAD_SIZE];
    fixture.write("big.bin", &contents);

    // Finish a whole download: the row is `done`.
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut body = Vec::new();
    response
        .stream
        .read_to_end(&mut body)
        .await
        .expect("the whole body arrives");
    assert_eq!(body.len(), DOWNLOAD_SIZE, "the whole file is served");
    let control = only_transfer(&fixture);
    assert_eq!(control.state, "done", "the last byte was written");

    // `done` is terminal and leaves the HTTP list (docs/host-api.md §8.1).
    let (status, cache, body) = get_transfers(&fixture, fixture.host.client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    assert_eq!(
        cache.as_deref(),
        Some("no-store"),
        "the listing is never cached"
    );
    assert!(
        transfers_array(&body).is_empty(),
        "a done Transfer leaves the listing, got: {body}"
    );

    // The control face still reports the row: an existing #88 behavior the
    // window and later feed slices rely on.
    let rows = fixture.host.transfers();
    assert_eq!(rows.len(), 1, "the registry keeps the done row: {rows:?}");
    assert_eq!(rows[0].state, "done", "the kept row is done");

    fixture.host.stop().await;
}

#[tokio::test]
async fn a_transfer_is_only_visible_to_its_own_devices_session() {
    let mut fixture = Fixture::start().await;
    fixture.write("big.bin", &vec![b'x'; DOWNLOAD_SIZE]);
    let first_device_id = fixture.paired_device_id();

    // A second, distinct Web Client pairs, so it holds its own Session and
    // Device (distinct User-Agent, docs/spec.md "Device names").
    let paired = fixture
        .host
        .second_client()
        .post(format!("{}/api/pair", fixture.host.url()))
        .json(&serde_json::json!({ "client": "web" }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(
        paired.status(),
        reqwest::StatusCode::OK,
        "the second client pairs"
    );

    // A paused Transfer belongs to the first client's Device.
    let mut response = fixture.raw_get("big.bin", None).await;
    assert_eq!(response.status, 200, "a full download is 200");
    let mut read_so_far = vec![0u8; PARTIAL_READ];
    response
        .stream
        .read_exact(&mut read_so_far)
        .await
        .expect("the body starts");
    drop(response.stream);
    wait_for_transfer(
        &fixture,
        |transfer| transfer.state == "paused",
        std::time::Duration::from_secs(2),
    )
    .await;

    // The owning Session sees it.
    let (status, _, body) = get_transfers(&fixture, fixture.host.client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    let transfers = transfers_array(&body);
    assert_eq!(
        transfers.len(),
        1,
        "the owning Session sees its Transfer, got: {body}"
    );
    assert_eq!(
        transfers[0]["device_id"].as_str(),
        Some(first_device_id.as_str()),
        "it belongs to the first Device"
    );

    // The other Device's Session never sees another Device's Transfer.
    let (status, _, body) = get_transfers(&fixture, fixture.host.second_client()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "a live Session is 200");
    assert!(
        transfers_array(&body).is_empty(),
        "another Device's Transfer must not be visible, got: {body}"
    );

    fixture.host.stop().await;
}
