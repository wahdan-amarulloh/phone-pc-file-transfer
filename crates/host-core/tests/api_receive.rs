//! Seam 1: Device→Host receive (issues #113 and #114, docs/host-api.md
//! §6.1–§6.5): the resume query, the open route, the `PUT` byte route and the
//! held-byte query, the persistent Partial and its sidecar, and the control
//! face's `device_to_host` Transfer rows. Driven in-process through the
//! cookie-jar HTTP client and the control face on an ephemeral port with
//! temporary folders. Assertions are on status codes, JSON payloads and bytes on
//! disk — never on the sidecar's filename or internal layout.

mod harness;

use harness::TestHost;
use serde_json::Value;
use std::time::{Duration, Instant};

/// Pairs a Companion App Device through `POST /api/pair` (Approval off) and
/// returns its `device_id` and the one-time `device_token` (docs/host-api.md
/// §4.2). The session cookie lands in the client's jar.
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

/// The JSON body of `POST /api/receive` (docs/host-api.md §6.3) for the given
/// identity; `source_path` and `folder` are optional.
fn receive_body(
    name: &str,
    size: u64,
    modified_ms: u64,
    source_path: Option<&str>,
    folder: Option<&str>,
) -> Value {
    let mut body = serde_json::json!({
        "name": name,
        "size": size,
        "modified_ms": modified_ms,
    });
    if let Some(source_path) = source_path {
        body["source_path"] = serde_json::Value::String(source_path.to_string());
    }
    if let Some(folder) = folder {
        body["folder"] = serde_json::Value::String(folder.to_string());
    }
    body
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

/// Percent-encodes one query value the way the contract's examples spell them
/// (`%20` for a space), so the Host's literal-`+` path rule is respected.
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
async fn resume_query(
    host: &TestHost,
    name: &str,
    size: u64,
    modified_ms: u64,
    source_path: Option<&str>,
    folder: Option<&str>,
) -> (u16, Value) {
    let mut query = format!(
        "name={}&size={size}&modified_ms={modified_ms}",
        encode_component(name)
    );
    if let Some(source_path) = source_path {
        query.push_str(&format!("&source_path={}", encode_component(source_path)));
    }
    if let Some(folder) = folder {
        query.push_str(&format!("&folder={}", encode_component(folder)));
    }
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

/// The error code of a contract error envelope.
fn error_code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or("")
}

/// Every regular file under `root`, recursively. Used to observe that the
/// Receive Folder holds no new Partial — a filesystem fact, not an internal
/// layout.
fn files_under(root: &std::path::Path) -> Vec<std::path::PathBuf> {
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

/// The `root_id` of the only Shared Folder, read from `GET /api/roots`.
async fn shared_root_id(host: &TestHost) -> String {
    let body: Value = host
        .client()
        .get(format!("{}/api/roots", host.url()))
        .send()
        .await
        .expect("GET /api/roots reaches the Host")
        .json()
        .await
        .expect("the roots body is JSON");
    body["roots"][0]["root_id"]
        .as_str()
        .expect("the Shared Folder is listed with a root_id")
        .to_string()
}

/// The names of one level of `path`, as `GET /api/list` reports them.
async fn list_names(host: &TestHost, root_id: &str, path: &str) -> (u16, Vec<String>) {
    let response = host
        .client()
        .get(format!("{}/api/list/{root_id}", host.url()))
        .query(&[("path", path)])
        .send()
        .await
        .expect("GET /api/list reaches the Host");
    let status = response.status().as_u16();
    let body: Value = response.json().await.expect("the list body is JSON");
    let names = body["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| entry["name"].as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default();
    (status, names)
}

/// `GET /api/files/{root_id}/{path}`, unread, so a test can assert its status.
async fn get_file(host: &TestHost, root_id: &str, path: &str) -> reqwest::Response {
    host.client()
        .get(format!("{}/api/files/{root_id}/{path}", host.url()))
        .send()
        .await
        .expect("GET /api/files reaches the Host")
}

/// A started Host with the temporary Receive Folder set through the control
/// face and Approval off, so Companion Devices pair immediately.
async fn started_host() -> TestHost {
    let mut host = TestHost::new();
    let folder = host.receive_folder().to_path_buf();
    host.set_receive_folder(Some(&folder))
        .expect("setting the Receive Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    host
}

/// The one Transfer row the control face reports, failing with all rows when
/// there is not exactly one.
fn only_transfer(host: &TestHost) -> host_core::TransferRecord {
    let transfers = host.transfers();
    assert_eq!(
        transfers.len(),
        1,
        "the control face reports exactly one Transfer, got: {transfers:?}"
    );
    transfers.into_iter().next().expect("one Transfer row")
}

// ---- PUT /api/receive/{transfer_id} and GET /api/receive/{transfer_id}
// (issue #114, docs/host-api.md §6.4–§6.5) -------------------------------

/// Pairs a Companion App Device and also returns the raw `host_session=…`
/// cookie value from the `Set-Cookie` header, so a raw TCP connection (a
/// dropped PUT) can present the same Session the jar holds.
async fn pair_companion_with_cookie(
    host: &TestHost,
    device_name: &str,
) -> (String, String, String) {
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
    assert_eq!(response.status().as_u16(), 200);
    let cookie = response
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .expect("an approved pair sets the Session cookie")
        .to_string();
    let body: Value = response.json().await.expect("the pair body is JSON");
    (
        body["device"]["device_id"]
            .as_str()
            .expect("a device_id")
            .to_string(),
        body["device_token"]
            .as_str()
            .expect("a device_token")
            .to_string(),
        cookie,
    )
}

/// Sends `PUT /api/receive/{transfer_id}` with the cookie jar's Session,
/// carrying `offset` in `X-Transfer-Offset` (`None` omits the header).
async fn put_with_offset(
    host: &TestHost,
    transfer_id: &str,
    offset: Option<&str>,
    body: &[u8],
) -> (u16, Value) {
    let mut request = host
        .client()
        .put(format!("{}/api/receive/{transfer_id}", host.url()))
        .header("content-type", "application/octet-stream")
        .body(body.to_vec());
    if let Some(offset) = offset {
        request = request.header("x-transfer-offset", offset);
    }
    let response = request
        .send()
        .await
        .expect("PUT /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the PUT body is JSON");
    (status, json)
}

/// `PUT /api/receive/{transfer_id}` at the exact offset.
async fn put_at(host: &TestHost, transfer_id: &str, offset: u64, body: &[u8]) -> (u16, Value) {
    put_with_offset(host, transfer_id, Some(&offset.to_string()), body).await
}

/// Sends `GET /api/receive/{transfer_id}` with the cookie jar's Session.
async fn get_receive(host: &TestHost, transfer_id: &str) -> (u16, Value) {
    let response = host
        .client()
        .get(format!("{}/api/receive/{transfer_id}", host.url()))
        .send()
        .await
        .expect("GET /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: Value = response.json().await.expect("the Transfer body is JSON");
    (status, json)
}

/// The optional `bytes` field of an error envelope (issue #114): present only
/// on `offset_mismatch`.
fn error_bytes(body: &Value) -> Option<u64> {
    body["error"]["bytes"].as_u64()
}

/// A deterministic payload: `len` bytes, each `seed` advanced by its index, so
/// a misplaced or reordered byte is visible to an exact comparison.
fn payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add(index as u8))
        .collect()
}

/// The one file under the Temporary Receive Folder whose content is exactly
/// `bytes` — a filesystem fact, without naming the Host's internal layout.
fn file_holding(root: &std::path::Path, bytes: &[u8]) -> Option<std::path::PathBuf> {
    files_under(root)
        .into_iter()
        .find(|path| std::fs::read(path).is_ok_and(|content| content == bytes))
}

/// Sends `DELETE /api/receive/{transfer_id}` with the cookie jar's Session,
/// `reason` omitted when `None` (issue #115, docs/host-api.md §6.6).
async fn delete_receive(
    host: &TestHost,
    transfer_id: &str,
    reason: Option<&str>,
) -> reqwest::Response {
    let mut request = host
        .client()
        .delete(format!("{}/api/receive/{transfer_id}", host.url()));
    if let Some(reason) = reason {
        request = request.query(&[("reason", reason)]);
    }
    request
        .send()
        .await
        .expect("DELETE /api/receive reaches the Host")
}

/// Signs the cookie jar in as an already-known Companion Device with its
/// `device_token` (docs/host-api.md §4.4), so a test can go back to a Device
/// whose Transfer it opened before another Device paired.
async fn sign_in_companion(host: &TestHost, device_token: &str) {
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
    assert_eq!(response.status().as_u16(), 200, "the Device Token signs in");
}

/// Waits (up to 10 s) for `transfer_id` to reach `state` on the control face,
/// then returns the row. The Host runs on its own runtime, so a polling loop
/// with a blocking sleep never starves it.
fn wait_for_state(host: &TestHost, transfer_id: &str, state: &str) -> host_core::TransferRecord {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let found = host
            .transfers()
            .into_iter()
            .find(|row| row.transfer_id == transfer_id);
        if let Some(row) = found {
            if row.state == state {
                return row;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the Transfer never reached {state}: {:?}",
            host.transfers()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits (up to 10 s) for `transfer_id` to report `bytes` on the control face,
/// then returns the row.
fn wait_for_bytes(host: &TestHost, transfer_id: &str, bytes: u64) -> host_core::TransferRecord {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let found = host
            .transfers()
            .into_iter()
            .find(|row| row.transfer_id == transfer_id);
        if let Some(row) = found {
            if row.bytes == bytes {
                return row;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the Transfer never reported {bytes} bytes: {:?}",
            host.transfers()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The bound socket address, for a raw connection instead of the HTTP client.
fn host_addr(host: &TestHost) -> std::net::SocketAddr {
    let bound = host.bound();
    std::net::SocketAddr::new(bound.ip, bound.port)
}

/// Writes `request` to a fresh connection and reads the whole response. The
/// request must carry `Connection: close`, so the Host ends the response and
/// the read reaches EOF.
fn raw_roundtrip(addr: std::net::SocketAddr, request: &[u8]) -> String {
    let mut stream = std::net::TcpStream::connect(addr).expect("the raw connection opens");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("the read timeout is set");
    std::io::Write::write_all(&mut stream, request).expect("the raw request is written");
    std::io::Write::flush(&mut stream).expect("the raw request is flushed");
    let mut response = Vec::new();
    std::io::Read::read_to_end(&mut stream, &mut response).expect("the raw response is read");
    String::from_utf8(response).expect("the response is UTF-8")
}

/// The status code of a raw HTTP/1.1 response's status line.
fn raw_status(response: &str) -> u16 {
    response
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0)
}

/// A raw `PUT /api/receive/{transfer_id}` with `chunks` in chunked framing —
/// no `Content-Length` for the Host to pre-check — and `Connection: close`.
/// Returns the response status line and body.
fn raw_chunked_put(
    host: &TestHost,
    transfer_id: &str,
    cookie: &str,
    offset: u64,
    chunks: &[&[u8]],
) -> String {
    let mut request = format!(
        "PUT /api/receive/{transfer_id} HTTP/1.1\r\nHost: host\r\nConnection: close\r\n\
         Cookie: {cookie}\r\nX-Transfer-Offset: {offset}\r\n\
         Content-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\n\r\n"
    )
    .into_bytes();
    for chunk in chunks {
        request.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        request.extend_from_slice(chunk);
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(b"0\r\n\r\n");
    raw_roundtrip(host_addr(host), &request)
}

/// Writes a raw `PUT` request whose `Content-Length` promises more bytes than
/// it sends — the first `prefix` bytes only — and then drops the connection,
/// so the Host sees a request that ends before its declared size.
fn raw_put_then_drop(
    host: &TestHost,
    transfer_id: &str,
    cookie: &str,
    offset: u64,
    prefix: &[u8],
    declared: u64,
) {
    let mut stream =
        std::net::TcpStream::connect(host_addr(host)).expect("the raw connection opens");
    let head = format!(
        "PUT /api/receive/{transfer_id} HTTP/1.1\r\nHost: host\r\n\
         Cookie: {cookie}\r\nX-Transfer-Offset: {offset}\r\n\
         Content-Type: application/octet-stream\r\nContent-Length: {declared}\r\n\r\n"
    );
    std::io::Write::write_all(&mut stream, head.as_bytes()).expect("the head is written");
    std::io::Write::write_all(&mut stream, prefix).expect("the prefix is written");
    std::io::Write::flush(&mut stream).expect("the prefix is flushed");
    // The connection ends here: the promise of `declared` bytes is unmet.
    drop(stream);
}

#[tokio::test]
async fn the_put_and_held_byte_routes_require_a_live_session() {
    let host = started_host().await;
    let bare = reqwest::Client::new();

    let response = bare
        .put(format!("{}/api/receive/t_missing", host.url()))
        .header("x-transfer-offset", "0")
        .header("content-type", "application/octet-stream")
        .body(b"x".to_vec())
        .send()
        .await
        .expect("the PUT reaches the Host");
    assert_eq!(response.status().as_u16(), 401, "no Session cookie is 401");
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "session_required");

    let response = bare
        .get(format!("{}/api/receive/t_missing", host.url()))
        .send()
        .await
        .expect("the GET reaches the Host");
    assert_eq!(response.status().as_u16(), 401, "no Session cookie is 401");
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "session_required");
}

#[tokio::test]
async fn a_put_streams_bytes_at_the_reported_offset() {
    let mut host = started_host().await;
    let (device_id, _token) = pair_companion(&host, "Pixel 6a").await;

    let size = 44u64;
    let first = payload(15, 1);
    let second = payload(25, 90);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    let (status, body) = put_at(&host, &transfer_id, 0, &first).await;
    assert_eq!(status, 200, "the first PUT at offset 0 is accepted: {body}");
    assert_eq!(body["transfer_id"], *transfer_id);
    assert_eq!(body["direction"], "device_to_host");
    assert_eq!(body["name"], "clip.mp4");
    assert_eq!(body["size"], size);
    assert_eq!(body["bytes"], 15, "the response reports the new held count");
    assert_eq!(body["state"], "running");
    assert_eq!(body["reason"], Value::Null);
    assert_eq!(body["device_id"], device_id);
    assert_eq!(body["folder_transfer_id"], Value::Null);
    assert_eq!(body["final_folder"], "");
    assert!(
        body["created_ms"].as_u64().is_some(),
        "the response carries created_ms: {body}"
    );

    // The Partial's on-disk prefix is exactly the bytes sent, in order.
    assert!(
        file_holding(host.receive_folder(), &first).is_some(),
        "the Partial holds exactly the first PUT's bytes"
    );

    // The row moves with the PUT on the control face.
    let transfer = only_transfer(&host);
    assert_eq!(transfer.transfer_id, transfer_id);
    assert_eq!(transfer.bytes, 15);
    assert_eq!(transfer.state, "running");
    assert_eq!(transfer.reason, None);

    // A second PUT at the reported offset appends.
    let (status, body) = put_at(&host, &transfer_id, 15, &second).await;
    assert_eq!(status, 200, "the second PUT continues at the held offset");
    assert_eq!(body["bytes"], 40);
    assert_eq!(body["state"], "running");

    let mut both = first.clone();
    both.extend_from_slice(&second);
    assert!(
        file_holding(host.receive_folder(), &both).is_some(),
        "the Partial holds exactly the bytes sent, in order"
    );

    // The held-byte query reports the running Transfer with its folder.
    let (status, body) = get_receive(&host, &transfer_id).await;
    assert_eq!(status, 200);
    assert_eq!(body["transfer_id"], *transfer_id);
    assert_eq!(body["bytes"], 40);
    assert_eq!(body["state"], "running");
    assert_eq!(body["final_folder"], "");

    // And the control face agrees.
    let transfer = only_transfer(&host);
    assert_eq!(transfer.bytes, 40);
    assert_eq!(transfer.state, "running");

    host.stop().await;
}

#[tokio::test]
async fn a_wrong_offset_writes_nothing_and_carries_the_true_byte_count() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let size = 30u64;
    let first = payload(10, 3);
    let rest = payload(20, 99);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    let (status, _body) = put_at(&host, &transfer_id, 0, &first).await;
    assert_eq!(status, 200, "the first PUT holds 10 bytes");

    // A wrong offset is refused with the true count, and nothing is written.
    let (status, body) = put_at(&host, &transfer_id, 3, &rest).await;
    assert_eq!(status, 409, "a wrong offset is refused");
    assert_eq!(error_code(&body), "offset_mismatch");
    assert_eq!(
        error_bytes(&body),
        Some(10),
        "the error body carries the true bytes: {body}"
    );
    assert!(
        file_holding(host.receive_folder(), &first).is_some(),
        "the held prefix is untouched"
    );
    let mut refused = first.clone();
    refused.extend_from_slice(&rest);
    assert!(
        file_holding(host.receive_folder(), &refused).is_none(),
        "a refused offset writes nothing"
    );
    assert_eq!(only_transfer(&host).bytes, 10);

    // A missing header is 400 invalid_request.
    let (status, body) = put_with_offset(&host, &transfer_id, None, &rest).await;
    assert_eq!(status, 400, "a missing X-Transfer-Offset is refused");
    assert_eq!(error_code(&body), "invalid_request");

    // A non-numeric header is 400 invalid_request too.
    let (status, body) = put_with_offset(&host, &transfer_id, Some("ten"), &rest).await;
    assert_eq!(status, 400, "a non-numeric offset is refused");
    assert_eq!(error_code(&body), "invalid_request");
    assert_eq!(error_bytes(&body), None, "no bytes on a plain error");

    // Nothing was written by either refused request.
    assert_eq!(
        file_holding(host.receive_folder(), &refused),
        None,
        "the refused PUTs still wrote nothing"
    );
    assert_eq!(only_transfer(&host).bytes, 10, "the held count never moved");

    host.stop().await;
}

#[tokio::test]
async fn the_final_put_renames_into_place_and_closes_the_transfer() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let size = 24u64;
    let all = payload(24, 7);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    let final_name = opened["final_name"]
        .as_str()
        .expect("a final_name")
        .to_string();
    assert_eq!(final_name, "clip.mp4", "the free name is kept");

    // The final PUT brings bytes to size and answers done.
    let (status, body) = put_at(&host, &transfer_id, 0, &all).await;
    assert_eq!(status, 200, "the final PUT finalizes: {body}");
    assert_eq!(body["bytes"], size);
    assert_eq!(body["state"], "done");
    assert_eq!(body["final_name"], "clip.mp4");
    assert_eq!(body["final_folder"], "");

    // The file exists under the final name with exactly the sent bytes.
    let finished = host.receive_folder().join("clip.mp4");
    assert_eq!(
        std::fs::read(&finished).expect("the finished file reads"),
        all,
        "the file holds the bytes sent, in order"
    );

    // The Partial and its sidecar are gone: the Receive Folder holds exactly
    // the one finished file.
    assert_eq!(
        files_under(host.receive_folder()),
        vec![finished],
        "the Partial and its sidecar were removed"
    );

    // The row is done with the full size.
    let transfer = only_transfer(&host);
    assert_eq!(transfer.transfer_id, transfer_id);
    assert_eq!(transfer.bytes, size);
    assert_eq!(transfer.state, "done");
    assert_eq!(transfer.reason, None);

    // The held-byte query is 404 once the Transfer was renamed into place.
    let (status, body) = get_receive(&host, &transfer_id).await;
    assert_eq!(status, 404);
    assert_eq!(error_code(&body), "not_found");

    // Another PUT answers transfer_closed.
    let (status, body) = put_at(&host, &transfer_id, size, b"late").await;
    assert_eq!(status, 409);
    assert_eq!(error_code(&body), "transfer_closed");

    host.stop().await;
}

#[tokio::test]
async fn a_final_name_taken_since_it_was_assigned_is_renamed_not_overwritten() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let all = payload(8, 11);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", 8, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    assert_eq!(opened["final_name"], "clip.mp4");

    // The name was free when it was assigned, and is taken by the time the
    // final PUT lands.
    std::fs::write(host.receive_folder().join("clip.mp4"), b"precious")
        .expect("the other file should be written");

    let (status, body) = put_at(&host, &transfer_id, 0, &all).await;
    assert_eq!(status, 200, "the final PUT still succeeds: {body}");
    assert_eq!(body["state"], "done");
    assert_ne!(
        body["final_name"], "clip.mp4",
        "the taken name is never reused"
    );
    let landed = body["final_name"]
        .as_str()
        .expect("a final_name")
        .to_string();

    // The other file is untouched and the Transfer landed under the new name.
    assert_eq!(
        std::fs::read(host.receive_folder().join("clip.mp4")).expect("the file reads"),
        b"precious",
        "the existing file is never overwritten"
    );
    assert_eq!(
        std::fs::read(host.receive_folder().join(&landed)).expect("the Transfer reads"),
        all,
        "the file landed under the fresh name"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_body_larger_than_the_declared_size_is_refused() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let size = 8u64;
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // A `Content-Length` greater than the remaining count is refused before
    // anything is written.
    let too_much = payload(9, 1);
    let (status, body) = put_at(&host, &transfer_id, 0, &too_much).await;
    assert_eq!(status, 413, "the over-long body is refused");
    assert_eq!(error_code(&body), "payload_too_large");
    assert_eq!(only_transfer(&host).bytes, 0, "nothing was written");
    assert_eq!(only_transfer(&host).state, "running");

    // The Transfer can still be completed afterwards.
    let exactly = payload(8, 1);
    let (status, body) = put_at(&host, &transfer_id, 0, &exactly).await;
    assert_eq!(status, 200, "a correct body is still accepted: {body}");
    assert_eq!(body["state"], "done", "the file length equals the size");

    host.stop().await;
}

#[tokio::test]
async fn a_chunked_body_that_crosses_the_declared_size_stops_at_size() {
    let mut host = started_host().await;
    let (_device_id, _token, cookie) = pair_companion_with_cookie(&host, "Pixel 6a").await;

    let size = 8u64;
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // A chunked body (no Content-Length to pre-check) that crosses the
    // boundary: the Host writes only up to size and refuses the rest.
    let over = payload(12, 2);
    let response = raw_chunked_put(&host, &transfer_id, &cookie, 0, &[&over[..6], &over[6..]]);
    assert_eq!(
        raw_status(&response),
        413,
        "the crossing body is refused: {response}"
    );

    // The Partial never exceeded size, and the Transfer never finalized.
    assert!(
        file_holding(host.receive_folder(), &over[..8]).is_some(),
        "the Host holds exactly size bytes"
    );
    // No file on disk holds more than the declared size of this Transfer: no
    // file starts with a longer prefix of the payload than the size allows
    // (a filesystem fact that stays agnostic of the Host's internal layout).
    assert!(
        files_under(host.receive_folder()).iter().all(|path| {
            std::fs::read(path)
                .is_ok_and(|content| !(content.len() > 8 && content.starts_with(&over)))
        }),
        "no file exceeds the declared size"
    );
    let transfer = only_transfer(&host);
    assert_eq!(transfer.bytes, size);
    assert_eq!(transfer.state, "running", "a refused body never finalizes");

    host.stop().await;
}

#[tokio::test]
async fn a_chunked_body_that_fills_the_size_then_sends_more_is_refused() {
    let mut host = started_host().await;
    let (_device_id, _token, cookie) = pair_companion_with_cookie(&host, "Pixel 6a").await;

    let size = 8u64;
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // The first chunk lands exactly on the declared size and a second chunk
    // rides behind it in the same body: the Host must refuse the PUT (413)
    // instead of finalizing `done` and silently dropping the tail bytes
    // (issue #114).
    let over = payload(12, 4);
    let response = raw_chunked_put(&host, &transfer_id, &cookie, 0, &[&over[..8], &over[8..]]);
    assert_eq!(
        raw_status(&response),
        413,
        "the past-boundary chunk is refused: {response}"
    );

    // The Partial holds exactly the declared size, never more, and the
    // Transfer never finalized.
    assert!(
        file_holding(host.receive_folder(), &over[..8]).is_some(),
        "the Host holds exactly size bytes"
    );
    assert!(
        files_under(host.receive_folder()).iter().all(|path| {
            std::fs::read(path)
                .is_ok_and(|content| !(content.len() > 8 && content.starts_with(&over)))
        }),
        "no file exceeds the declared size"
    );
    let transfer = only_transfer(&host);
    assert_eq!(transfer.bytes, size);
    assert_eq!(transfer.state, "running", "a refused body never finalizes");

    host.stop().await;
}

#[tokio::test]
async fn a_connection_that_ends_early_pauses_and_a_resume_finishes() {
    let mut host = started_host().await;
    let (device_id, _token, cookie) = pair_companion_with_cookie(&host, "Pixel 6a").await;

    let size = 40u64;
    let modified = 1730000000000u64;
    let all = payload(40, 21);
    let prefix = all[..15].to_vec();
    let rest = all[15..].to_vec();
    let (status, opened) =
        post_receive(&host, &receive_body("clip.mp4", size, modified, None, None)).await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // The connection ends mid-body: the Host holds the prefix and pauses.
    raw_put_then_drop(&host, &transfer_id, &cookie, 0, &prefix, size);
    let row = wait_for_state(&host, &transfer_id, "paused");
    assert_eq!(row.reason, Some("device_offline"));
    assert_eq!(row.bytes, 15, "the bytes already written are kept");
    assert!(
        file_holding(host.receive_folder(), &prefix).is_some(),
        "the Partial and its bytes survive the early end"
    );

    // The held-byte query shows the paused Transfer.
    let (status, body) = get_receive(&host, &transfer_id).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "paused");
    assert_eq!(body["reason"], "device_offline");
    assert_eq!(body["bytes"], 15);
    assert_eq!(body["final_folder"], "");

    // The resume query and a resume POST both report the bytes held.
    let (status, body) = resume_query(&host, "clip.mp4", size, modified, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(body["match"]["transfer_id"], *transfer_id);
    assert_eq!(body["match"]["bytes"], 15);

    // A direct PUT to the paused row is refused.
    let (status, body) = put_at(&host, &transfer_id, 15, &rest).await;
    assert_eq!(status, 409, "a paused Transfer takes no PUT");
    assert_eq!(error_code(&body), "transfer_not_running");
    assert_eq!(only_transfer(&host).state, "paused");

    // The resume POST re-opens the same Transfer at the held offset.
    let (status, resumed) =
        post_receive(&host, &receive_body("clip.mp4", size, modified, None, None)).await;
    assert_eq!(status, 200, "a paused Partial resumes with POST");
    assert_eq!(resumed["transfer_id"], *transfer_id);
    assert_eq!(resumed["bytes"], 15);
    assert_eq!(resumed["state"], "running");

    // The PUT at the reported offset continues and finishes.
    let (status, body) = put_at(&host, &transfer_id, 15, &rest).await;
    assert_eq!(status, 200, "the resumed PUT finishes: {body}");
    assert_eq!(body["bytes"], size);
    assert_eq!(body["state"], "done");

    // The file holds exactly the bytes sent, in order, at the declared size.
    let finished =
        std::fs::read(host.receive_folder().join("clip.mp4")).expect("the finished file reads");
    assert_eq!(finished, all, "the resume kept every byte in order");
    assert_eq!(finished.len() as u64, size, "the file's length equals size");

    assert_eq!(device_id, row.device_id);
    host.stop().await;
}

#[tokio::test]
async fn the_held_byte_query_is_scoped_to_the_session_and_its_live_transfers() {
    let mut host = started_host().await;
    let (device_id, _token) = pair_companion(&host, "Pixel 6a").await;

    let size = 20u64;
    let half = payload(10, 4);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // A running Transfer is visible with every §8.1 field plus final_folder.
    let (status, body) = get_receive(&host, &transfer_id).await;
    assert_eq!(status, 200, "the running Transfer is visible: {body}");
    assert_eq!(body["transfer_id"], *transfer_id);
    assert_eq!(body["direction"], "device_to_host");
    assert_eq!(body["name"], "clip.mp4");
    assert_eq!(body["final_name"], "clip.mp4");
    assert_eq!(body["size"], size);
    assert_eq!(body["bytes"], 0);
    assert_eq!(body["state"], "running");
    assert_eq!(body["reason"], Value::Null);
    assert_eq!(body["device_id"], device_id);
    assert_eq!(body["folder_transfer_id"], Value::Null);
    assert_eq!(body["final_folder"], "");
    assert!(body["created_ms"].as_u64().is_some());

    // A second Device sees neither the Transfer nor a route into it.
    pair_companion(&host, "Pixel 7").await;
    let (status, body) = get_receive(&host, &transfer_id).await;
    assert_eq!(status, 404, "another Device's Transfer is 404, not 403");
    assert_eq!(error_code(&body), "not_found");
    let (status, body) = put_at(&host, &transfer_id, 0, &half).await;
    assert_eq!(status, 404, "another Device cannot PUT");
    assert_eq!(error_code(&body), "not_found");
    assert!(file_holding(host.receive_folder(), &half).is_none());

    // An unknown id is 404 for the owner too.
    let (status, body) = get_receive(&host, "t_nope").await;
    assert_eq!(status, 404);
    assert_eq!(error_code(&body), "not_found");

    host.stop().await;
}

#[tokio::test]
async fn a_restart_over_the_same_app_data_holds_and_finishes_the_bytes() {
    let mut first = TestHost::new();
    let receive_folder = first.receive_folder().to_path_buf();
    first
        .set_receive_folder(Some(&receive_folder))
        .expect("setting the Receive Folder should persist");
    first.start().await;
    first.set_approval_required(false);
    let (device_id, device_token) = pair_companion(&first, "Pixel 6a").await;

    let size = 30u64;
    let modified = 1730000000000u64;
    let all = payload(30, 5);
    let prefix = all[..12].to_vec();
    let rest = all[12..].to_vec();
    let (status, opened) = post_receive(
        &first,
        &receive_body("clip.mp4", size, modified, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    let final_name = opened["final_name"]
        .as_str()
        .expect("a final_name")
        .to_string();

    // Half the file is sent before the Host stops; the row does not survive,
    // but the held bytes do.
    let (status, body) = put_at(&first, &transfer_id, 0, &prefix).await;
    assert_eq!(status, 200);
    assert_eq!(body["bytes"], 12);

    first.stop().await;

    // A fresh Host over the same app-data and Receive Folder, with the same
    // Companion Device identity.
    let mut second = TestHost::over_app_data(first.app_data());
    second
        .set_receive_folder(Some(&receive_folder))
        .expect("reusing the same Receive Folder should persist");
    second.start().await;

    let response = second
        .client()
        .post(format!("{}/api/session", second.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_token": device_token,
        }))
        .send()
        .await
        .expect("POST /api/session reaches the Host");
    assert_eq!(response.status().as_u16(), 200, "the Device Token signs in");
    let session: Value = response.json().await.expect("the session body is JSON");
    assert_eq!(session["device"]["device_id"], device_id);

    // The resume query reports the bytes held.
    let (status, body) = resume_query(&second, "clip.mp4", size, modified, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(body["match"]["transfer_id"], *transfer_id);
    assert_eq!(body["match"]["bytes"], 12);

    // The PUT route alone answers 404 until the row is re-opened with POST.
    let (status, body) = put_at(&second, &transfer_id, 12, &rest).await;
    assert_eq!(status, 404, "a row that was never re-opened is unknown");
    assert_eq!(error_code(&body), "not_found");

    // POST re-opens the Partial with the same id and the held bytes.
    let (status, resumed) = post_receive(
        &second,
        &receive_body("clip.mp4", size, modified, None, None),
    )
    .await;
    assert_eq!(status, 200, "the Partial re-opens after a restart");
    assert_eq!(resumed["transfer_id"], *transfer_id);
    assert_eq!(resumed["final_name"], *final_name);
    assert_eq!(resumed["bytes"], 12);
    assert_eq!(resumed["state"], "running");

    // The PUT at the sidecar's offset finishes the Transfer.
    let (status, body) = put_at(&second, &transfer_id, 12, &rest).await;
    assert_eq!(status, 200, "the resumed PUT finishes: {body}");
    assert_eq!(body["state"], "done");
    assert_eq!(body["bytes"], size);

    let finished =
        std::fs::read(receive_folder.join(&final_name)).expect("the finished file reads");
    assert_eq!(finished, all, "the bytes survived the restart in order");
    assert_eq!(finished.len() as u64, size, "the file's length equals size");

    second.stop().await;
    drop(first);
}

#[tokio::test]
async fn both_receive_routes_require_a_live_session() {
    let host = started_host().await;
    let bare = reqwest::Client::new();

    let resume = bare
        .get(format!("{}/api/receive/resume", host.url()))
        .query(&[
            ("name", "a.bin".to_string()),
            ("size", "1".to_string()),
            ("modified_ms", "2".to_string()),
        ])
        .send()
        .await
        .expect("the resume query reaches the Host");
    assert_eq!(resume.status().as_u16(), 401, "no Session cookie is 401");
    let body: Value = resume.json().await.expect("the error body is JSON");
    assert_eq!(
        error_code(&body),
        "session_required",
        "the body carries the contract's error code"
    );

    let open = bare
        .post(format!("{}/api/receive", host.url()))
        .json(&receive_body("a.bin", 1, 2, None, None))
        .send()
        .await
        .expect("the open request reaches the Host");
    assert_eq!(open.status().as_u16(), 401, "no Session cookie is 401");
    let body: Value = open.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "session_required");
}

#[tokio::test]
async fn a_fresh_transfer_is_201_with_the_full_transfer_object() {
    let mut host = started_host().await;
    let (device_id, _token) = pair_companion(&host, "Pixel 6a").await;

    let (status, body) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201, "a fresh Transfer is 201");
    assert!(
        body["transfer_id"].as_str().is_some(),
        "the response mints a transfer_id: {body}"
    );
    assert_eq!(body["direction"], "device_to_host");
    assert_eq!(body["name"], "clip.mp4");
    assert_eq!(body["final_name"], "clip.mp4");
    assert_eq!(body["size"], 123);
    assert_eq!(body["bytes"], 0, "a fresh Partial holds no bytes");
    assert_eq!(body["state"], "running");
    assert_eq!(body["reason"], Value::Null);
    assert_eq!(body["device_id"], device_id);
    assert_eq!(body["folder_transfer_id"], Value::Null);
    assert_eq!(body["final_folder"], "", "absent folder is the root");
    assert_eq!(body["poll_after_ms"], Value::Null, "the queue is #12");
    assert!(
        body["created_ms"].as_u64().is_some(),
        "the response carries created_ms: {body}"
    );

    let transfer = only_transfer(&host);
    assert_eq!(
        transfer.transfer_id,
        body["transfer_id"].as_str().expect("a transfer_id"),
        "the opened Transfer is in the control face's list"
    );
    assert_eq!(transfer.direction, "device_to_host");
    assert_eq!(transfer.name, "clip.mp4");
    assert_eq!(transfer.size, 123);
    assert_eq!(transfer.bytes, 0);
    assert_eq!(transfer.state, "running");
    assert_eq!(transfer.reason, None);
    assert_eq!(transfer.device_id, device_id);

    host.stop().await;
}

#[tokio::test]
async fn a_resume_query_without_a_partial_answers_null() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (status, body) = resume_query(&host, "gone.mp4", 10, 5, None, None).await;
    assert_eq!(status, 200, "no match is not an error");
    assert_eq!(body["match"], Value::Null, "no Partial matches");

    host.stop().await;
}

#[tokio::test]
async fn a_second_post_with_the_same_identity_resumes() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (fresh_status, fresh) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(fresh_status, 201);
    let transfer_id = fresh["transfer_id"].as_str().expect("a transfer_id");
    let final_name = fresh["final_name"].as_str().expect("a final_name");

    // The resume query finds the Partial the fresh open created.
    let (status, body) = resume_query(&host, "clip.mp4", 123, 1730000000000, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["match"]["transfer_id"], *transfer_id,
        "the query answers the same transfer_id"
    );
    assert_eq!(body["match"]["bytes"], 0);
    assert_eq!(body["match"]["final_name"], *final_name);

    // The second POST with all six identity fields equal resumes.
    let before = files_under(host.receive_folder()).len();
    let (status, resumed) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 200, "a resumed Partial is 200");
    assert_eq!(
        resumed["transfer_id"], *transfer_id,
        "the resume keeps the same transfer_id"
    );
    assert_eq!(resumed["final_name"], *final_name);
    assert_eq!(resumed["bytes"], 0);
    assert_eq!(resumed["state"], "running");

    // No second Partial and no second Transfer row: the resume added no file to
    // the Receive Folder, and the query still names exactly the one Partial.
    assert_eq!(
        files_under(host.receive_folder()).len(),
        before,
        "a resume creates no second Partial"
    );
    assert_eq!(host.transfers().len(), 1, "no second Transfer row");
    let (status, query) = resume_query(&host, "clip.mp4", 123, 1730000000000, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"]["transfer_id"], *transfer_id,
        "the one Partial still matches after the resume"
    );

    host.stop().await;
}

#[tokio::test]
async fn changing_any_identity_field_starts_a_fresh_transfer() {
    let mut host = started_host().await;
    let (device_id, _token) = pair_companion(&host, "Pixel 6a").await;

    let base_name = "clip.mp4";
    let base_path = Some("/storage/emulated/0/DCIM/clip.mp4");
    let base_folder = Some("Phone backups");
    let (status, first) = post_receive(
        &host,
        &receive_body(base_name, 123, 1730000000000, base_path, base_folder),
    )
    .await;
    assert_eq!(status, 201, "the first open is fresh");
    let first_id = first["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // Each changed identity differs from the Partial on disk in exactly one of
    // the six fields, so it is a fresh Transfer (201, a new id) and the resume
    // query for the changed identity finds no match *before* the fresh open
    // creates its own Partial.
    let changed_identities = [
        // A change of the source name.
        (
            "other.mp4",
            123u64,
            1730000000000u64,
            base_path,
            base_folder,
        ),
        // A change of the source path.
        (
            base_name,
            123,
            1730000000000,
            Some("/storage/emulated/0/Movies/clip.mp4"),
            base_folder,
        ),
        // Dropping the recorded source_path is a change too.
        (base_name, 123, 1730000000000, None, base_folder),
        // A change of the size.
        (base_name, 124, 1730000000000, base_path, base_folder),
        // A change of the modified time.
        (base_name, 123, 1730000000001, base_path, base_folder),
        // A change of the destination folder.
        (
            base_name,
            123,
            1730000000000,
            base_path,
            Some("Phone backups/2026"),
        ),
    ];
    for (name, size, modified_ms, source_path, folder) in changed_identities {
        let (status, query) =
            resume_query(&host, name, size, modified_ms, source_path, folder).await;
        assert_eq!(
            status, 200,
            "the query for a changed identity still answers"
        );
        assert_eq!(
            query["match"],
            Value::Null,
            "the changed identity {name:?} in {folder:?} matches no Partial"
        );

        let (status, changed) = post_receive(
            &host,
            &receive_body(name, size, modified_ms, source_path, folder),
        )
        .await;
        assert_eq!(
            status, 201,
            "the changed identity {name:?} in {folder:?} is a fresh Transfer"
        );
        assert_ne!(
            changed["transfer_id"], first_id,
            "a changed identity mints a new transfer_id"
        );
        assert_eq!(
            changed["final_folder"],
            folder.unwrap_or(""),
            "the response echoes the normalized destination folder"
        );

        // Now the changed identity is its own Partial, and the query names only
        // that one.
        let (status, query) =
            resume_query(&host, name, size, modified_ms, source_path, folder).await;
        assert_eq!(status, 200, "the query still answers");
        assert_eq!(query["match"]["transfer_id"], changed["transfer_id"]);
    }

    // A change of the Device: a second Companion App pairs with its own id.
    let (second_id, _token) = pair_companion(&host, "Pixel 7").await;
    assert_ne!(second_id, device_id, "a second Device has its own id");

    // The other Device's Session sees no Partial for the same identity.
    let (status, query) =
        resume_query(&host, base_name, 123, 1730000000000, base_path, base_folder).await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"],
        Value::Null,
        "the first Device's Partial never matches the second Device"
    );

    let (status, changed) = post_receive(
        &host,
        &receive_body(base_name, 123, 1730000000000, base_path, base_folder),
    )
    .await;
    assert_eq!(status, 201, "a changed Device is a fresh Transfer");
    assert_ne!(changed["transfer_id"], first_id);

    // The resume query under the new Session's Device matches the new Device's
    // own Partial — never the first Device's.
    let (status, query) =
        resume_query(&host, base_name, 123, 1730000000000, base_path, base_folder).await;
    assert_eq!(status, 200);
    assert_ne!(
        query["match"]["transfer_id"], first_id,
        "the other Device's Partial never matches"
    );
    assert_eq!(
        query["match"]["transfer_id"], changed["transfer_id"],
        "the query finds the changed Device's own Partial"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_missing_destination_folder_is_created_on_post() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (status, body) = post_receive(
        &host,
        &receive_body(
            "clip.mp4",
            123,
            1730000000000,
            None,
            Some("Phone backups/2026"),
        ),
    )
    .await;
    assert_eq!(status, 201);
    assert_eq!(body["final_folder"], "Phone backups/2026");
    let destination = host.receive_folder().join("Phone backups").join("2026");
    assert!(
        destination.is_dir(),
        "the missing destination folder was created"
    );

    // The resume query for the now-existing folder finds the Partial.
    let (status, query) = resume_query(
        &host,
        "clip.mp4",
        123,
        1730000000000,
        None,
        Some("Phone backups/2026"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"]["transfer_id"], body["transfer_id"],
        "the Partial in the created folder matches"
    );

    host.stop().await;
}

#[tokio::test]
async fn a_folder_that_escapes_the_receive_folder_is_refused() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // A link inside the Receive Folder pointing outside it (a junction on
    // Windows, a symlink on Unix).
    let outside = tempfile::TempDir::new().expect("the outside folder should exist");
    harness::create_dir_link(&host.receive_folder().join("escape"), outside.path());

    let (status, body) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, Some("escape")),
    )
    .await;
    assert_eq!(status, 403, "a junction out of the root is refused");
    assert_eq!(error_code(&body), "outside_root");

    let (status, body) =
        resume_query(&host, "clip.mp4", 123, 1730000000000, None, Some("escape")).await;
    assert_eq!(status, 403, "the resume query refuses the escape too");
    assert_eq!(error_code(&body), "outside_root");

    host.stop().await;
}

#[tokio::test]
async fn a_folder_swapped_for_a_link_after_the_post_is_refused_at_finalize() {
    let mut host = started_host().await;
    let (_device_id, _token, _cookie) = pair_companion_with_cookie(&host, "Pixel 6a").await;

    // The POST records a subfolder of the Receive Folder and creates it.
    let size = 12u64;
    let all = payload(12, 9);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, Some("sub")),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // All but the last chunk is sent, so the final PUT is the one that
    // finalizes.
    let (status, body) = put_at(&host, &transfer_id, 0, &all[..8]).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "running");

    // Then the recorded folder is swapped for a link pointing outside the
    // Receive Folder (a junction on Windows, a symlink on Unix) — the swap a
    // finalize must not follow (issue #114 review).
    let outside = tempfile::TempDir::new().expect("the outside folder should exist");
    std::fs::remove_dir(host.receive_folder().join("sub"))
        .expect("the destination folder is removed for the swap");
    harness::create_dir_link(&host.receive_folder().join("sub"), outside.path());

    let (status, body) = put_at(&host, &transfer_id, 8, &all[8..]).await;
    assert_eq!(
        status, 403,
        "a folder swapped for a link out of the root is refused at finalize: {body}"
    );
    assert_eq!(error_code(&body), "outside_root");

    // Nothing was renamed outside the Receive Folder, and the Transfer never
    // finalized.
    assert!(
        outside
            .path()
            .read_dir()
            .expect("the outside folder lists")
            .next()
            .is_none(),
        "no file landed outside the Receive Folder"
    );
    let transfer = only_transfer(&host);
    assert_eq!(transfer.bytes, size, "the bytes were counted");
    assert_ne!(
        transfer.state, "done",
        "a refused finalize never completes: {:?}",
        transfer
    );
    assert!(
        file_holding(host.receive_folder(), &all).is_some(),
        "the Partial is intact, exactly the bytes sent"
    );

    host.stop().await;
}

#[tokio::test]
async fn malformed_segments_and_names_are_refused() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // A `..` folder segment (percent-encoded) is invalid_path on both routes.
    let (status, body) = post_receive(
        &host,
        &receive_body("clip.mp4", 123, 1730000000000, None, Some("../outside")),
    )
    .await;
    assert_eq!(status, 400, "a `..` folder segment is refused");
    assert_eq!(error_code(&body), "invalid_path");

    let (status, body) = resume_query(
        &host,
        "clip.mp4",
        123,
        1730000000000,
        None,
        Some("../outside"),
    )
    .await;
    assert_eq!(status, 400, "a `..` folder segment is refused on the query");
    assert_eq!(error_code(&body), "invalid_path");

    // A name carrying a separator, no name at all, or a Windows drive/root
    // prefix never escapes the destination: it is not a single plain file name.
    for bad in [
        "nested/clip.mp4",
        "nested\\clip.mp4",
        "",
        ".",
        "..",
        "C:evil.txt",
        "C:..\\evil.txt",
    ] {
        let (status, body) =
            post_receive(&host, &receive_body(bad, 123, 1730000000000, None, None)).await;
        assert_eq!(
            status, 400,
            "the name {bad:?} is not a single plain file name"
        );
        assert_eq!(error_code(&body), "invalid_request");
    }

    // Nothing was written outside the destination, and no Transfer opened.
    assert!(
        host.transfers().is_empty(),
        "refused requests open no Transfer, got: {:?}",
        host.transfers()
    );
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "a refused name writes nothing, got: {:?}",
        files_under(host.receive_folder())
    );

    host.stop().await;
}

#[tokio::test]
async fn a_malformed_body_is_invalid_request() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let response = host
        .client()
        .post(format!("{}/api/receive", host.url()))
        .header("content-type", "application/json")
        .body("{ not json")
        .send()
        .await
        .expect("the request reaches the Host");
    assert_eq!(response.status().as_u16(), 400);
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "invalid_request");

    // A missing required field is invalid_request too.
    let (status, body) = post_receive(&host, &serde_json::json!({ "name": "clip.mp4" })).await;
    assert_eq!(status, 400, "size and modified_ms are required");
    assert_eq!(error_code(&body), "invalid_request");

    host.stop().await;
}

#[tokio::test]
async fn a_corrupt_partial_record_is_ignored_and_the_host_keeps_serving() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (status, first) = post_receive(&host, &receive_body("first.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "the first open is fresh");
    let first_id = first["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // Deliberate internals fixture (issue #113 review): unlike the rest of
    // this suite, this test mutates and asserts on the internal `.json`
    // sidecar layout — the files under the Receive Folder carrying the
    // sidecars — to simulate a crash mid-write. The behavior asserted (a
    // corrupt record is a non-match, the Host keeps serving) is external; the
    // mutation itself is not.

    // Overwrite every document the Host stored for its Partials with a
    // truncated, unreadable one — what a crash mid-write or a stray hand could
    // leave behind.
    let records: Vec<std::path::PathBuf> = files_under(host.receive_folder())
        .into_iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    assert!(
        !records.is_empty(),
        "the fresh Partial left a Host document behind"
    );
    for record in &records {
        std::fs::write(record, "{ truncated").expect("the record should be overwritten");
    }

    // The corrupt Partial is no longer a match, and the Host answers instead of
    // crashing.
    let (status, body) = resume_query(&host, "first.mp4", 10, 5, None, None).await;
    assert_eq!(status, 200, "a corrupt Partial never fails the query");
    assert_eq!(
        body["match"],
        Value::Null,
        "a corrupt Partial is ignored as a non-match"
    );

    // A re-send with that identity starts over as a fresh Transfer.
    let (status, restarted) =
        post_receive(&host, &receive_body("first.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "a corrupt Partial is not resumed");
    assert_ne!(restarted["transfer_id"], first_id);

    // A second, healthy Partial alongside still matches after the corruption.
    let (status, second) =
        post_receive(&host, &receive_body("second.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "the Host keeps serving after a corrupt record");
    let (status, body) = resume_query(&host, "second.mp4", 10, 5, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["match"]["transfer_id"], second["transfer_id"],
        "the healthy Partial still matches"
    );

    host.stop().await;
}

#[tokio::test]
async fn the_partials_store_is_not_client_reachable() {
    let mut host = TestHost::new();
    let shared = host.shared_folder().join("Shared");
    std::fs::create_dir_all(&shared).expect("the Shared Folder should exist");
    host.add_shared_folder(&shared)
        .expect("adding the Shared Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    pair_companion(&host, "Pixel 6a").await;
    let root_id = shared_root_id(&host).await;

    // The default Receive Folder is <first Shared Folder>/Received, so the
    // Host's own Partial store sits under a folder a Device can list.
    let (status, _fresh) = post_receive(&host, &receive_body("clip.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201);
    let receive = host
        .configured_receive_folder()
        .expect("the Host has a Receive Folder");

    // The one entry the fresh Partial created beside the files is the Host's
    // store; discover its name rather than assuming it.
    let entries: Vec<String> = std::fs::read_dir(&receive)
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "the fresh Partial created one Host-owned folder: {entries:?}"
    );
    let store = entries[0].clone();

    // A user's own file next to it is unaffected.
    std::fs::write(receive.join("note.txt"), "hi").expect("the file should be written");

    // The store never appears in a listing.
    let (status, names) = list_names(&host, &root_id, "Received").await;
    assert_eq!(status, 200);
    assert_eq!(
        names,
        vec!["note.txt".to_string()],
        "the Partial store is not listed"
    );
    assert!(
        !names.contains(&store),
        "the Host's Partial store is never listed"
    );

    // Its contents cannot be downloaded even when a file is really there.
    let probe = receive.join(&store).join("probe.txt");
    std::fs::write(&probe, "secret").expect("the probe file should be written");
    assert!(probe.is_file(), "the probe file exists on disk");
    let response = get_file(&host, &root_id, &format!("Received/{store}/probe.txt")).await;
    assert_eq!(
        response.status().as_u16(),
        404,
        "a path inside the Partial store is not served"
    );
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    // The store's folder itself is not listable either.
    let (status, _names) = list_names(&host, &root_id, &format!("Received/{store}")).await;
    assert_eq!(status, 404, "the Partial store is not a listable folder");

    // A normal file in the same folder downloads.
    let response = get_file(&host, &root_id, "Received/note.txt").await;
    assert_eq!(
        response.status().as_u16(),
        200,
        "other files are unaffected"
    );
    assert_eq!(response.text().await.expect("the body reads"), "hi");

    host.stop().await;
}

#[tokio::test]
async fn an_alias_to_the_partials_store_is_hidden_and_refused() {
    let mut host = TestHost::new();
    let shared = host.shared_folder().join("Shared");
    std::fs::create_dir_all(&shared).expect("the Shared Folder should exist");
    host.add_shared_folder(&shared)
        .expect("adding the Shared Folder should persist");
    host.start().await;
    host.set_approval_required(false);
    pair_companion(&host, "Pixel 6a").await;
    let root_id = shared_root_id(&host).await;

    // A fresh Partial creates the Host's own store under the Receive Folder.
    let (status, _fresh) = post_receive(&host, &receive_body("clip.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201);
    let receive = host
        .configured_receive_folder()
        .expect("the Host has a Receive Folder");
    let store = std::fs::read_dir(&receive)
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .next()
        .expect("the fresh Partial created the Host's store folder");
    let probe = receive.join(&store).join("probe.txt");
    std::fs::write(&probe, "secret").expect("the probe file should be written");

    // A Device-created link whose own name is not the reserved one, but which
    // resolves into the store. A canonical-path check must catch it; the name
    // alone does not (issue #113).
    harness::create_dir_link(&receive.join("photos"), &receive.join(&store));
    std::fs::write(receive.join("note.txt"), "hi").expect("the file should be written");

    // The store is hidden and so is the alias, while normal entries list.
    let (status, names) = list_names(&host, &root_id, "Received").await;
    assert_eq!(status, 200);
    assert_eq!(
        names,
        vec!["note.txt".to_string()],
        "the alias into the Partial store is not listed"
    );

    // The alias is not a listable folder either.
    let (status, names) = list_names(&host, &root_id, "Received/photos").await;
    assert_eq!(
        status, 404,
        "a folder that resolves into the Partial store is not listable: {names:?}"
    );

    // Nor does the alias serve a file that really is in the store.
    let response = get_file(&host, &root_id, "Received/photos/probe.txt").await;
    assert_eq!(
        response.status().as_u16(),
        404,
        "a path through an alias into the Partial store is not served"
    );
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    // A sibling normal file is unaffected.
    let response = get_file(&host, &root_id, "Received/note.txt").await;
    assert_eq!(
        response.status().as_u16(),
        200,
        "other files are unaffected"
    );
    assert_eq!(response.text().await.expect("the body reads"), "hi");

    host.stop().await;
}

#[tokio::test]
async fn the_partials_store_name_is_not_a_file_name() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // The store's name is Host-internal; accepting it as a final name would
    // collide with the store folder at finalize (issue #113). Windows folds
    // file names case-insensitively and strips trailing dots and spaces, so
    // every spelling that names the same folder — `.HOST-PARTIALS`,
    // `.host-partials.`, `.host-partials ` — is refused, compared the same way
    // the final-name assignment folds.
    for name in [
        ".host-partials",
        ".HOST-PARTIALS",
        ".host-partials.",
        ".host-partials ",
    ] {
        let (status, body) = post_receive(&host, &receive_body(name, 10, 5, None, None)).await;
        assert_eq!(
            status, 400,
            "the reserved store name {name:?} is not a file name"
        );
        assert_eq!(error_code(&body), "invalid_request");

        let (status, body) = resume_query(&host, name, 10, 5, None, None).await;
        assert_eq!(
            status, 400,
            "the resume query refuses the reserved name {name:?}"
        );
        assert_eq!(error_code(&body), "invalid_request");
    }

    // Nothing was created or half-created: a normal name still opens fresh.
    let (status, _fresh) = post_receive(&host, &receive_body("clip.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "an ordinary name is still accepted");

    host.stop().await;
}

#[tokio::test]
async fn the_partials_store_is_not_a_destination_folder() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    // The Host's own Partial store is never a destination, on either route and
    // under any casing, at any depth (issue #113). Windows strips a component's
    // trailing dots and spaces when it names the folder, so `.host-partials.`
    // and `.host-partials ` name the store too — and the store does not exist
    // yet here, so a `create` would be the request that makes it.
    for folder in [
        ".host-partials",
        ".HOST-PARTIALS",
        "nested/.host-partials",
        ".host-partials.",
        ".host-partials ",
        "new/.host-partials.",
    ] {
        let (status, body) =
            post_receive(&host, &receive_body("clip.mp4", 10, 5, None, Some(folder))).await;
        assert_eq!(
            status, 400,
            "the Partial store {folder:?} is not a destination folder"
        );
        assert_eq!(error_code(&body), "invalid_path");

        let (status, body) = resume_query(&host, "clip.mp4", 10, 5, None, Some(folder)).await;
        assert_eq!(
            status, 400,
            "the resume query refuses the Partial store {folder:?}"
        );
        assert_eq!(error_code(&body), "invalid_path");
    }

    // Nothing was created or half-created by the refused requests — and in
    // particular the create path never made the store itself: the Receive
    // Folder holds no entry at all.
    assert!(
        host.transfers().is_empty(),
        "refused destinations open no Transfer, got: {:?}",
        host.transfers()
    );
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "a refused destination writes nothing, got: {:?}",
        files_under(host.receive_folder())
    );
    let entries: Vec<String> = std::fs::read_dir(host.receive_folder())
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.is_empty(),
        "a refused destination creates no folder, not even the store: {entries:?}"
    );

    // A destination that resolves into the store through a Device-created link
    // is refused on its canonical path, not on its own name (issue #113).
    let (status, _fresh) = post_receive(&host, &receive_body("first.mp4", 10, 5, None, None)).await;
    assert_eq!(status, 201, "the store itself is created by a normal open");
    let store = std::fs::read_dir(host.receive_folder())
        .expect("the Receive Folder lists")
        .filter_map(|entry| entry.ok())
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(".host-partials")
        })
        .expect("a normal open created the Partial store")
        .path();
    harness::create_dir_link(&host.receive_folder().join("photos"), &store);

    for folder in ["photos", "photos/deeper"] {
        let (status, body) =
            post_receive(&host, &receive_body("clip.mp4", 10, 5, None, Some(folder))).await;
        assert_eq!(
            status, 400,
            "the alias {folder:?} into the store is refused"
        );
        assert_eq!(error_code(&body), "invalid_path");

        let (status, body) = resume_query(&host, "clip.mp4", 10, 5, None, Some(folder)).await;
        assert_eq!(status, 400, "the resume query refuses the alias {folder:?}");
        assert_eq!(error_code(&body), "invalid_path");
    }

    host.stop().await;
}

#[tokio::test]
async fn a_folder_that_is_an_existing_file_is_refused() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    std::fs::write(host.receive_folder().join("note.txt"), b"hi")
        .expect("the existing file should be written");

    // A destination whose existing component is a file, not a folder, is not a
    // folder the Host can create into (issue #113).
    for folder in ["note.txt", "note.txt/sub"] {
        let (status, body) =
            post_receive(&host, &receive_body("clip.mp4", 10, 5, None, Some(folder))).await;
        assert_eq!(status, 400, "the file component {folder:?} is refused");
        assert_eq!(error_code(&body), "invalid_path");

        let (status, body) = resume_query(&host, "clip.mp4", 10, 5, None, Some(folder)).await;
        assert_eq!(status, 400, "the resume query refuses the file {folder:?}");
        assert_eq!(error_code(&body), "invalid_path");
    }

    // The existing file is untouched and nothing was opened or created.
    assert_eq!(
        std::fs::read(host.receive_folder().join("note.txt")).expect("the file survives"),
        b"hi",
        "the existing file is untouched"
    );
    assert!(
        host.transfers().is_empty(),
        "refused destinations open no Transfer, got: {:?}",
        host.transfers()
    );
    assert_eq!(
        files_under(host.receive_folder()).len(),
        1,
        "only the pre-existing file is there, got: {:?}",
        files_under(host.receive_folder())
    );

    host.stop().await;
}

#[tokio::test]
async fn an_existing_file_is_never_overwritten_and_a_resume_keeps_the_name() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    std::fs::write(host.receive_folder().join("holiday.jpg"), b"precious")
        .expect("the existing file should be written");

    let (status, fresh) = post_receive(
        &host,
        &receive_body("holiday.jpg", 456, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201, "the first open is fresh");
    let final_name = fresh["final_name"].as_str().expect("a final_name");
    assert_ne!(
        final_name, "holiday.jpg",
        "a collision is renamed, never overwritten"
    );

    assert_eq!(
        std::fs::read(host.receive_folder().join("holiday.jpg")).expect("the file survives"),
        b"precious",
        "the existing file is untouched"
    );

    // A resume keeps the sidecar's final name.
    let (status, resumed) = post_receive(
        &host,
        &receive_body("holiday.jpg", 456, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 200, "the same identity resumes");
    assert_eq!(
        resumed["final_name"], *final_name,
        "the resume keeps the assigned final name"
    );
    assert_eq!(resumed["transfer_id"], fresh["transfer_id"]);

    host.stop().await;
}

#[tokio::test]
async fn a_restart_over_the_same_app_data_resumes_the_partial() {
    let mut first = TestHost::new();
    let receive_folder = first.receive_folder().to_path_buf();
    first
        .set_receive_folder(Some(&receive_folder))
        .expect("setting the Receive Folder should persist");
    first.start().await;
    first.set_approval_required(false);
    let (device_id, device_token) = pair_companion(&first, "Pixel 6a").await;

    let (status, fresh) = post_receive(
        &first,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = fresh["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    let final_name = fresh["final_name"]
        .as_str()
        .expect("a final_name")
        .to_string();

    first.stop().await;

    // A fresh Host over the same app-data, the same Receive Folder and the
    // same Companion Device identity re-sends with the same identity and the
    // Host answers with the bytes it holds (docs/host-api.md §6.1).
    let mut second = TestHost::over_app_data(first.app_data());
    second
        .set_receive_folder(Some(&receive_folder))
        .expect("reusing the same Receive Folder should persist");
    second.start().await;

    let response = second
        .client()
        .post(format!("{}/api/session", second.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_token": device_token,
        }))
        .send()
        .await
        .expect("POST /api/session reaches the Host");
    assert_eq!(response.status().as_u16(), 200, "the Device Token signs in");
    let session: Value = response.json().await.expect("the session body is JSON");
    assert_eq!(
        session["device"]["device_id"], device_id,
        "the Device Token restores the same Device identity"
    );

    let (status, query) = resume_query(&second, "clip.mp4", 123, 1730000000000, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(
        query["match"]["transfer_id"], transfer_id,
        "the sidecar survived the restart"
    );
    assert_eq!(query["match"]["final_name"], final_name);
    assert_eq!(query["match"]["bytes"], 0);

    let (status, resumed) = post_receive(
        &second,
        &receive_body("clip.mp4", 123, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 200, "the Partial resumes after a restart");
    assert_eq!(resumed["transfer_id"], transfer_id);
    assert_eq!(resumed["final_name"], final_name);
    assert_eq!(resumed["bytes"], 0);

    let transfer = only_transfer(&second);
    assert_eq!(transfer.transfer_id, transfer_id);
    assert_eq!(transfer.direction, "device_to_host");
    assert_eq!(transfer.device_id, device_id);
    assert_eq!(transfer.state, "running");
    assert_eq!(transfer.bytes, 0);

    second.stop().await;
    drop(first);
}

// ---- DELETE /api/receive/{transfer_id}: cancel and close the receive path
// (issue #115, docs/host-api.md §6.6) ------------------------------------

#[tokio::test]
async fn the_cancel_route_requires_a_live_session() {
    let mut host = started_host().await;
    let bare = reqwest::Client::new();

    let response = bare
        .delete(format!("{}/api/receive/t_missing", host.url()))
        .send()
        .await
        .expect("the DELETE reaches the Host");
    assert_eq!(response.status().as_u16(), 401, "no Session cookie is 401");
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "session_required");

    host.stop().await;
}

#[tokio::test]
async fn a_cancel_with_no_reason_removes_the_partial_and_marks_cancelled() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let size = 40u64;
    let modified = 1730000000000u64;
    let (status, opened) =
        post_receive(&host, &receive_body("clip.mp4", size, modified, None, None)).await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    let (status, _body) = put_at(&host, &transfer_id, 0, &payload(12, 1)).await;
    assert_eq!(status, 200, "the Transfer holds 12 bytes");
    assert!(
        file_holding(host.receive_folder(), &payload(12, 1)).is_some(),
        "the Partial is on disk before the cancel"
    );

    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(response.status().as_u16(), 204, "the cancel succeeds");
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|value| value.to_str().ok()),
        Some("no-store"),
        "the 204 carries Cache-Control: no-store"
    );
    assert!(
        response
            .bytes()
            .await
            .expect("the 204 body reads")
            .is_empty(),
        "204 carries no body"
    );

    // The Partial file and its sidecar are gone from the Receive Folder.
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "the Partial and its sidecar were removed, got: {:?}",
        files_under(host.receive_folder())
    );

    // The resume query no longer matches the identity.
    let (status, body) = resume_query(&host, "clip.mp4", size, modified, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(body["match"], Value::Null, "the cancelled Partial is gone");

    // The held-byte query is 404.
    let (status, body) = get_receive(&host, &transfer_id).await;
    assert_eq!(status, 404);
    assert_eq!(error_code(&body), "not_found");

    // The control face reports the terminal row with the default reason.
    let transfer = only_transfer(&host);
    assert_eq!(transfer.transfer_id, transfer_id);
    assert_eq!(transfer.state, "cancelled");
    assert_eq!(transfer.reason, Some("cancelled_by_user"));

    // A later PUT is transfer_closed while the terminal row remains.
    let (status, body) = put_at(&host, &transfer_id, 12, &payload(28, 60)).await;
    assert_eq!(status, 409, "a cancelled Transfer takes no PUT: {body}");
    assert_eq!(error_code(&body), "transfer_closed");

    host.stop().await;
}

#[tokio::test]
async fn a_source_changed_cancel_fails_the_transfer_and_a_second_delete_is_not_found() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let size = 30u64;
    let modified = 1730000000000u64;
    let (status, opened) =
        post_receive(&host, &receive_body("clip.mp4", size, modified, None, None)).await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    let (status, _body) = put_at(&host, &transfer_id, 0, &payload(10, 2)).await;
    assert_eq!(status, 200);

    let response = delete_receive(&host, &transfer_id, Some("source_changed")).await;
    assert_eq!(response.status().as_u16(), 204);
    assert!(
        response
            .bytes()
            .await
            .expect("the 204 body reads")
            .is_empty(),
        "204 carries no body"
    );

    assert!(
        files_under(host.receive_folder()).is_empty(),
        "the Partial and its sidecar were removed"
    );

    // The client's stated reason is honoured: the row is failed.
    let transfer = only_transfer(&host);
    assert_eq!(transfer.state, "failed");
    assert_eq!(transfer.reason, Some("source_changed"));

    // The failed row keeps its listing place, but the Partial is gone, so a
    // second DELETE finds the id removed.
    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(response.status().as_u16(), 404, "the id is now removed");
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    host.stop().await;
}

#[tokio::test]
async fn a_done_transfer_cannot_be_cancelled_and_keeps_its_file() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let size = 24u64;
    let all = payload(24, 7);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    let (status, body) = put_at(&host, &transfer_id, 0, &all).await;
    assert_eq!(status, 200);
    assert_eq!(body["state"], "done");

    let finished = host.receive_folder().join("clip.mp4");
    let length = std::fs::metadata(&finished)
        .expect("the finished file exists")
        .len();

    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(response.status().as_u16(), 409, "a done Transfer is closed");
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "transfer_closed");

    // The finished file is never touched.
    assert_eq!(
        std::fs::read(&finished).expect("the finished file reads"),
        all,
        "the finished file keeps its bytes"
    );
    assert_eq!(
        std::fs::metadata(&finished)
            .expect("the finished file exists")
            .len(),
        length,
        "the finished file keeps its length"
    );
    let transfer = only_transfer(&host);
    assert_eq!(transfer.state, "done", "the done row is untouched");

    host.stop().await;
}

#[tokio::test]
async fn a_paused_transfer_is_cancelled_and_a_second_delete_is_not_found() {
    let mut host = started_host().await;
    let (_device_id, _token, cookie) = pair_companion_with_cookie(&host, "Pixel 6a").await;

    let size = 40u64;
    let all = payload(40, 21);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // The connection ends mid-body: the row pauses with the prefix held.
    raw_put_then_drop(&host, &transfer_id, &cookie, 0, &all[..15], size);
    wait_for_state(&host, &transfer_id, "paused");

    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(response.status().as_u16(), 204);
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "no .part file or sidecar is left behind, got: {:?}",
        files_under(host.receive_folder())
    );
    let transfer = only_transfer(&host);
    assert_eq!(transfer.state, "cancelled");
    assert_eq!(transfer.reason, Some("cancelled_by_user"));

    // A second DELETE finds the id removed.
    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(response.status().as_u16(), 404);
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    // An unknown id is 404 too.
    let response = delete_receive(&host, "t_nope", None).await;
    assert_eq!(response.status().as_u16(), 404);
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    host.stop().await;
}

#[tokio::test]
async fn another_devices_transfer_is_not_found_to_its_session() {
    let mut host = started_host().await;
    let (first_id, first_token) = pair_companion(&host, "Pixel 6a").await;

    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", 30, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    assert_eq!(opened["device_id"], first_id);

    // A second Device pairs; the jar's Session is now its own.
    pair_companion(&host, "Pixel 7").await;
    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(
        response.status().as_u16(),
        404,
        "another Device's Transfer is 404, not 403"
    );
    let body: Value = response.json().await.expect("the error body is JSON");
    assert_eq!(error_code(&body), "not_found");

    // The other Device's Transfer was not touched.
    assert!(
        !files_under(host.receive_folder()).is_empty(),
        "the first Device's Partial survived"
    );
    assert_eq!(only_transfer(&host).state, "running");

    // The owner can still cancel it: the Device Token signs back in.
    sign_in_companion(&host, &first_token).await;
    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(response.status().as_u16(), 204);
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "the owner's cancel removed the Partial"
    );

    host.stop().await;
}

#[tokio::test]
async fn an_unsupported_reason_is_invalid_request_and_cancels_nothing() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", 30, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    for reason in ["out_of_space", "SOURCE_CHANGED", ""] {
        let response = delete_receive(&host, &transfer_id, Some(reason)).await;
        assert_eq!(
            response.status().as_u16(),
            400,
            "the reason {reason:?} is not one the contract names"
        );
        let body: Value = response.json().await.expect("the error body is JSON");
        assert_eq!(error_code(&body), "invalid_request");
    }

    // Nothing was cancelled: the Partial and the running row are intact.
    assert!(
        !files_under(host.receive_folder()).is_empty(),
        "a refused reason deletes nothing"
    );
    assert_eq!(only_transfer(&host).state, "running");

    host.stop().await;
}

#[tokio::test]
async fn a_cancel_removes_the_sidecar_when_the_partial_file_is_already_gone() {
    let mut host = started_host().await;
    pair_companion(&host, "Pixel 6a").await;

    let size = 20u64;
    let modified = 1730000000000u64;
    let held = payload(10, 3);
    let (status, opened) =
        post_receive(&host, &receive_body("clip.mp4", size, modified, None, None)).await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();
    let (status, _body) = put_at(&host, &transfer_id, 0, &held).await;
    assert_eq!(status, 200);

    // A crash that took the Partial's file but left the Host's record: the
    // Partial is found by the bytes it holds, never by its internal name, so
    // this stays an observable-files fixture rather than a layout assertion.
    let partial = file_holding(host.receive_folder(), &held).expect("the Partial exists on disk");
    std::fs::remove_file(&partial).expect("the Partial file is removed");
    assert_eq!(
        files_under(host.receive_folder()).len(),
        1,
        "only the Host's record of the Partial remains"
    );

    // The cancel still removes the record and answers 204.
    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(
        response.status().as_u16(),
        204,
        "a remaining sidecar is still removed"
    );
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "the sidecar was removed, got: {:?}",
        files_under(host.receive_folder())
    );
    let transfer = only_transfer(&host);
    assert_eq!(transfer.state, "cancelled");
    assert_eq!(transfer.reason, Some("cancelled_by_user"));

    host.stop().await;
}

/// Opens a raw `PUT /api/receive/{transfer_id}` with a declared
/// `Content-Length`, writes the `prefix` bytes and returns the still-open
/// connection, so the test holds the body open while it cancels.
fn raw_put_open(
    host: &TestHost,
    transfer_id: &str,
    cookie: &str,
    offset: u64,
    declared: u64,
    prefix: &[u8],
) -> std::net::TcpStream {
    let mut stream =
        std::net::TcpStream::connect(host_addr(host)).expect("the raw connection opens");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("the read timeout is set");
    let head = format!(
        "PUT /api/receive/{transfer_id} HTTP/1.1\r\nHost: host\r\nConnection: close\r\n\
         Cookie: {cookie}\r\nX-Transfer-Offset: {offset}\r\n\
         Content-Type: application/octet-stream\r\nContent-Length: {declared}\r\n\r\n"
    );
    std::io::Write::write_all(&mut stream, head.as_bytes()).expect("the head is written");
    std::io::Write::write_all(&mut stream, prefix).expect("the prefix is written");
    std::io::Write::flush(&mut stream).expect("the prefix is flushed");
    stream
}

#[tokio::test]
async fn cancelling_a_streaming_put_leaves_no_partial_and_never_a_done_transfer() {
    let mut host = started_host().await;
    let (_device_id, _token, cookie) = pair_companion_with_cookie(&host, "Pixel 6a").await;

    let size = 32u64;
    let all = payload(32, 6);
    let (status, opened) = post_receive(
        &host,
        &receive_body("clip.mp4", size, 1730000000000, None, None),
    )
    .await;
    assert_eq!(status, 201);
    let transfer_id = opened["transfer_id"]
        .as_str()
        .expect("a transfer_id")
        .to_string();

    // The PUT streams its first half and holds the body open.
    let mut stream = raw_put_open(&host, &transfer_id, &cookie, 0, size, &all[..12]);
    wait_for_bytes(&host, &transfer_id, 12);

    // The cancel runs while the PUT is still streaming: it answers 204 and
    // removes the Partial under the mutation lock.
    let response = delete_receive(&host, &transfer_id, None).await;
    assert_eq!(response.status().as_u16(), 204);
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "the cancel removed the Partial and its sidecar mid-PUT, got: {:?}",
        files_under(host.receive_folder())
    );
    assert_eq!(only_transfer(&host).state, "cancelled");

    // The rest of the body arrives: the PUT must stop without writing it and
    // without creating a done Transfer.
    let _ = std::io::Write::write_all(&mut stream, &all[12..]);
    let _ = std::io::Write::flush(&mut stream);
    let mut response_bytes = Vec::new();
    let _ = std::io::Read::read_to_end(&mut stream, &mut response_bytes);
    let answer = String::from_utf8_lossy(&response_bytes).to_string();
    // `0` is a connection the Host closed with no answer (a best-effort close);
    // any answer must be the closed Transfer, never `200 running`/`done`.
    let interrupted = raw_status(&answer);
    assert!(
        interrupted == 0 || interrupted == 409,
        "the interrupted PUT is never answered as a live Transfer: {answer:?}"
    );

    // Nothing was written after the cancel, and the Transfer is not done.
    assert!(
        files_under(host.receive_folder()).is_empty(),
        "the cancelled Transfer left no file behind, got: {:?}",
        files_under(host.receive_folder())
    );
    let transfer = only_transfer(&host);
    assert_eq!(transfer.state, "cancelled", "the row stays cancelled");
    assert_eq!(transfer.bytes, 12, "no further bytes were counted");

    // The resume query no longer matches, and a later PUT is closed.
    let (status, body) = resume_query(&host, "clip.mp4", size, 1730000000000, None, None).await;
    assert_eq!(status, 200);
    assert_eq!(body["match"], Value::Null);
    let (status, body) = put_at(&host, &transfer_id, 12, &all[12..]).await;
    assert_eq!(status, 409, "a cancelled Transfer takes no PUT: {body}");
    assert_eq!(error_code(&body), "transfer_closed");

    host.stop().await;
}
